//! Universal GitHub repository classification, maintenance, and security analysis engine.
//!
//! This module analyzes arbitrary GitHub repositories using structured evidence gathered
//! from repository metadata, file trees, manifests, READMEs, releases, and security
//! advisories. It never invents installation instructions or security findings.

use crate::audit::{DetailedRelease, UpstreamReleaseAsset};
use crate::self_update::{find_checksum_asset, parse_provider_digest};
use std::collections::{BTreeMap, BTreeSet};

/// Parsed GitHub repository reference (`OWNER/REPO`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepoSpec {
    pub owner: String,
    pub repo: String,
}

impl GitHubRepoSpec {
    /// Parse `OWNER/REPO`, `https://github.com/OWNER/REPO`, or `https://github.com/OWNER/REPO.git`.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("Repository identifier cannot be empty".into());
        }

        let path = if let Some(rest) = trimmed
            .strip_prefix("https://github.com/")
            .or_else(|| trimmed.strip_prefix("http://github.com/"))
            .or_else(|| trimmed.strip_prefix("github.com/"))
        {
            if trimmed.starts_with("http://") {
                return Err(
                    "Refusing insecure http:// GitHub URL; use https:// or OWNER/REPO".into(),
                );
            }
            rest
        } else {
            if trimmed.contains("://") {
                return Err("Only GitHub repositories are supported for universal analysis".into());
            }
            trimmed
        };

        let mut parts = path.split('/');
        let owner = parts.next().unwrap_or_default();
        let raw_repo = parts.next().unwrap_or_default();
        let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);

        if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
            return Err(
                "Repository must be OWNER/REPOSITORY or https://github.com/OWNER/REPOSITORY".into(),
            );
        }

        for part in [owner, repo] {
            if part == "."
                || part == ".."
                || !part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(format!("Invalid GitHub repository component: {part}"));
            }
        }

        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
        })
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// Primary or secondary category of a GitHub repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RepoCategory {
    OpmPackage,
    SoftwareProject,
    PrebuiltSoftware,
    Configuration,
    AssetsAndPersonalization,
    DocumentationOnly,
    Empty,
    Unsuitable,
    Mixed,
}

impl RepoCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpmPackage => "OPM-native package",
            Self::SoftwareProject => "Installable software project",
            Self::PrebuiltSoftware => "Prebuilt software release",
            Self::Configuration => "Configuration / dotfiles repository",
            Self::AssetsAndPersonalization => "Personalization / asset repository",
            Self::DocumentationOnly => "Documentation-only repository",
            Self::Empty => "Empty repository",
            Self::Unsuitable => "Unsuitable / non-installable repository",
            Self::Mixed => "Mixed-content repository",
        }
    }
}

/// Confidence level assigned to an evidence-based classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }
}

/// Recognized build system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildSystem {
    OpmManifest,
    Cargo,
    CMake,
    Make,
    Meson,
    Autotools,
    PythonPyproject,
    PythonSetupPy,
    GoModules,
    NodeNpm,
    NodePnpm,
    NodeYarn,
    Gradle,
    Maven,
    ShellScript,
    Unknown,
}

impl BuildSystem {
    pub fn label(&self) -> &'static str {
        match self {
            Self::OpmManifest => "OPM native release",
            Self::Cargo => "Cargo (Rust)",
            Self::CMake => "CMake (C/C++)",
            Self::Make => "Make",
            Self::Meson => "Meson",
            Self::Autotools => "Autotools",
            Self::PythonPyproject => "Python (pyproject.toml)",
            Self::PythonSetupPy => "Python (setup.py)",
            Self::GoModules => "Go modules",
            Self::NodeNpm => "npm (Node.js)",
            Self::NodePnpm => "pnpm (Node.js)",
            Self::NodeYarn => "Yarn (Node.js)",
            Self::Gradle => "Gradle (Java/Kotlin)",
            Self::Maven => "Maven (Java/Kotlin)",
            Self::ShellScript => "Shell application",
            Self::Unknown => "None / Unknown",
        }
    }
}

/// Recommended installation method derived from concrete evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStrategy {
    OpmNativeRelease {
        asset: String,
        has_checksum: bool,
    },
    VerifiedPrebuiltRelease {
        asset: String,
        checksum_source: String,
    },
    UnverifiedPrebuiltRelease {
        asset: String,
    },
    GuidedSourceBuild {
        build_system: BuildSystem,
        entry_point: Option<String>,
        commands: Vec<String>,
    },
    ManualConfigurationOnly,
    AssetOnly,
    None,
}

impl InstallStrategy {
    pub fn label(&self) -> String {
        match self {
            Self::OpmNativeRelease { .. } => "OPM-native verified release".into(),
            Self::VerifiedPrebuiltRelease { .. } => "Verified prebuilt GitHub release".into(),
            Self::UnverifiedPrebuiltRelease { .. } => "Prebuilt GitHub release (unverified)".into(),
            Self::GuidedSourceBuild { build_system, .. } => {
                format!("Source build ({})", build_system.label())
            }
            Self::ManualConfigurationOnly => {
                "Manual configuration placement (no auto-overwrite)".into()
            }
            Self::AssetOnly => "Asset / resource repository (no software installation)".into(),
            Self::None => "No supported installation path identified".into(),
        }
    }
}

/// High-level suitability decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSuitability {
    ReadyNativeOpm,
    ReadyPrebuilt,
    ReadySourceBuild,
    RequiresReview,
    NotInstallable,
    Blocked,
}

impl InstallSuitability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReadyNativeOpm => "SUITABLE (OPM-NATIVE)",
            Self::ReadyPrebuilt => "SUITABLE (PREBUILT RELEASE)",
            Self::ReadySourceBuild => "SUITABLE WITH BUILD (SOURCE)",
            Self::RequiresReview => "REQUIRES USER REVIEW",
            Self::NotInstallable => "NOT INSTALLABLE",
            Self::Blocked => "BLOCKED",
        }
    }
}

/// Exact maintenance classification distinguishing archived, read-only, unavailable, and unclear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceStatus {
    Active {
        last_commit: Option<String>,
        last_release: Option<String>,
    },
    Archived {
        last_commit: Option<String>,
        last_release: Option<String>,
    },
    RestrictedPermissions {
        detail: String,
    },
    Stale {
        last_commit: Option<String>,
        last_release: Option<String>,
        months_inactive: u64,
    },
    TemporarilyUnavailable {
        detail: String,
    },
    InsufficientInspection {
        detail: String,
    },
    Unclear {
        detail: String,
    },
}

impl MaintenanceStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Active { .. } => "ACTIVE",
            Self::Archived { .. } => "ARCHIVED REPOSITORY",
            Self::RestrictedPermissions { .. } => "READ-ONLY / RESTRICTED PERMISSIONS",
            Self::Stale { .. } => "POSSIBLY UNMAINTAINED (STALE)",
            Self::TemporarilyUnavailable { .. } => "TEMPORARILY UNAVAILABLE",
            Self::InsufficientInspection { .. } => "INSUFFICIENT INSPECTION",
            Self::Unclear { .. } => "MAINTENANCE STATUS UNCLEAR",
        }
    }

    pub fn is_archived(&self) -> bool {
        matches!(self, Self::Archived { .. })
    }
}

/// The six required evidence-based security classifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SecurityStatus {
    NoKnownIssuesFound,
    MaintenanceWarning,
    Unverified,
    SecurityWarning,
    KnownVulnerability,
    Blocked,
}

impl SecurityStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoKnownIssuesFound => "NO KNOWN ISSUES FOUND",
            Self::MaintenanceWarning => "MAINTENANCE WARNING",
            Self::Unverified => "UNVERIFIED",
            Self::SecurityWarning => "SECURITY WARNING",
            Self::KnownVulnerability => "KNOWN VULNERABILITY",
            Self::Blocked => "BLOCKED",
        }
    }

    pub const fn requires_acknowledgement(self) -> bool {
        !matches!(self, Self::NoKnownIssuesFound | Self::Blocked)
    }

    pub const fn is_blocked(self) -> bool {
        matches!(self, Self::Blocked)
    }
}

/// Single verifiable finding supporting a classification or security decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceItem {
    pub kind: &'static str,
    pub detail: String,
}

/// A known security advisory returned by an upstream provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityAdvisory {
    pub id: String,
    pub cve_id: Option<String>,
    pub severity: String,
    pub summary: String,
    pub url: Option<String>,
}

/// File entry in the inspected repository tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFileEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub executable: bool,
}

/// Repository metadata gathered from GitHub or a fixture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryMetadata {
    pub owner: String,
    pub name: String,
    pub description: Option<String>,
    pub primary_language: Option<String>,
    pub default_branch: String,
    pub archived: bool,
    pub disabled: bool,
    pub fork: bool,
    pub empty: bool,
    pub license: Option<String>,
    pub topics: Vec<String>,
    pub homepage: Option<String>,
    pub pushed_at: Option<String>,
    pub updated_at: Option<String>,
    /// Permission metadata if available (e.g. current user cannot push).
    /// Lack of push access is NEVER treated as proof software is unsafe.
    pub viewer_can_push: Option<bool>,
    pub restriction_note: Option<String>,
}

/// Availability state of an upstream inspection query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectionData<T> {
    Available(T),
    /// Data was returned, but is incomplete (e.g., GitHub truncated recursive tree).
    Partial {
        data: T,
        reason: String,
    },
    Unavailable(String),
    NotChecked,
}

/// Complete snapshot fed into the pure analyzer (enables deterministic fixture testing).
#[derive(Debug, Clone)]
pub struct RepositorySnapshot {
    pub metadata: RepositoryMetadata,
    pub tree: InspectionData<Vec<RepoFileEntry>>,
    pub file_contents: BTreeMap<String, String>,
    pub latest_release: InspectionData<Option<DetailedRelease>>,
    pub latest_commit_date: InspectionData<Option<String>>,
    pub advisories: InspectionData<Vec<SecurityAdvisory>>,
    pub dependabot_alerts: InspectionData<Vec<SecurityAdvisory>>,
    pub target_os: String,
    pub target_arch: String,
    /// Optional reference date (`YYYY-MM-DD`) used for deterministic staleness checks.
    pub reference_date: Option<String>,
}

/// Extracted dependency/prerequisite entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencySummary {
    pub ecosystem: String,
    pub name: String,
    pub requirement: Option<String>,
}

/// Release asset candidate evaluated for host compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseArtifactInfo {
    pub name: String,
    pub size: u64,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub compatible: bool,
    pub checksum_source: Option<String>,
    pub download_url: String,
}

/// Final analysis report presented to users and consumed by installation policy.
#[derive(Debug, Clone)]
pub struct RepositoryAnalysis {
    pub owner: String,
    pub name: String,
    pub description: Option<String>,
    pub category: RepoCategory,
    pub secondary_categories: Vec<RepoCategory>,
    /// Specific classification subtype (e.g. "Electron desktop application", "CLI tool", "Library").
    pub subtype: Option<String>,
    pub confidence: Confidence,
    pub languages: Vec<String>,
    pub build_systems: Vec<BuildSystem>,
    pub entry_points: Vec<String>,
    pub dependencies: Vec<DependencySummary>,
    pub prerequisites: Vec<String>,
    pub available_releases: Option<String>,
    pub release_date: Option<String>,
    pub release_artifacts: Vec<ReleaseArtifactInfo>,
    pub selected_artifact: Option<ReleaseArtifactInfo>,
    pub supported_architectures: Vec<String>,
    pub install_strategy: InstallStrategy,
    pub suitability: InstallSuitability,
    pub suitability_reason: String,
    pub maintenance_status: MaintenanceStatus,
    pub security_status: SecurityStatus,
    pub security_evidence: Vec<EvidenceItem>,
    pub advisories: Vec<SecurityAdvisory>,
    pub warnings: Vec<String>,
    pub limitations: Vec<String>,
    pub partial_analysis: bool,
    pub requires_acknowledgement: bool,
}

/// Provider abstraction for inspecting a GitHub repository.
pub trait RepositoryInspector {
    fn inspect(
        &self,
        spec: &GitHubRepoSpec,
        target_os: &str,
        target_arch: &str,
    ) -> Result<RepositorySnapshot, String>;
}

/// Pure, deterministic analysis engine.
pub fn analyze_repository(snapshot: &RepositorySnapshot) -> RepositoryAnalysis {
    let meta = &snapshot.metadata;
    let owner = meta.owner.clone();
    let name = meta.name.clone();

    let mut warnings = Vec::new();
    let mut limitations = Vec::new();
    let mut security_evidence = Vec::new();
    let mut languages = Vec::new();
    let mut build_systems = Vec::new();
    let mut entry_points = Vec::new();
    let mut dependencies = Vec::new();
    let mut prerequisites = Vec::new();
    let mut all_advisories = Vec::new();

    if let Some(primary) = &meta.primary_language {
        if !primary.trim().is_empty() {
            languages.push(primary.clone());
        }
    }

    let mut partial_analysis = false;
    let mut tree_incomplete = false;
    let tree_entries: &[RepoFileEntry] = match &snapshot.tree {
        InspectionData::Available(entries) => entries.as_slice(),
        InspectionData::Partial { data, reason } => {
            partial_analysis = true;
            tree_incomplete = true;
            limitations.push(format!("Partial repository file tree: {reason}"));
            data.as_slice()
        }
        InspectionData::Unavailable(reason) => {
            partial_analysis = true;
            limitations.push(format!("Repository file tree unavailable: {reason}"));
            &[]
        }
        InspectionData::NotChecked => {
            partial_analysis = true;
            limitations.push("Repository file tree was not inspected.".into());
            &[]
        }
    };

    let files: Vec<&RepoFileEntry> = tree_entries.iter().filter(|e| !e.is_dir).collect();
    let lower_paths: BTreeSet<String> = files.iter().map(|f| f.path.to_ascii_lowercase()).collect();
    let root_names: BTreeSet<String> = files
        .iter()
        .filter(|f| !f.path.contains('/'))
        .map(|f| f.path.to_ascii_lowercase())
        .collect();

    // 1. Check empty repository.
    let is_empty =
        meta.empty || (matches!(snapshot.tree, InspectionData::Available(_)) && files.is_empty());

    // 2. Inspect manifests, languages, build systems, and entry points.
    let has_opm_manifest = root_names.contains("opm.toml")
        || matches!(
            &snapshot.latest_release,
            InspectionData::Available(Some(rel)) | InspectionData::Partial { data: Some(rel), .. }
                if rel.assets.iter().any(|a| a.name == "opm.toml")
        );
    if has_opm_manifest {
        build_systems.push(BuildSystem::OpmManifest);
    }

    let mut has_software_evidence = false;
    let mut has_library_only_manifest = false;
    let mut has_config_evidence = false;
    let mut has_asset_evidence = false;
    let mut has_docs_evidence = false;
    let mut is_electron_app = false;
    let mut config_matches = 0usize;
    let mut strong_config_matches = 0usize;
    let mut asset_matches = 0usize;
    let mut standalone_asset_matches = 0usize;
    let mut doc_matches = 0usize;
    let mut unexpected_executables = Vec::new();

    // Cargo / Rust
    if root_names.contains("cargo.toml") {
        push_unique(&mut languages, "Rust");
        push_unique_build(&mut build_systems, BuildSystem::Cargo);
        push_unique(&mut prerequisites, "cargo / rustc");

        let has_bin_src = lower_paths.contains("src/main.rs")
            || lower_paths
                .iter()
                .any(|p| p.starts_with("src/bin/") && p.ends_with(".rs"));
        let cargo_text = find_content(&snapshot.file_contents, "Cargo.toml");
        let manifest_has_bin = cargo_text.map(|c| c.contains("[[bin]]")).unwrap_or(false);
        let is_workspace = cargo_text
            .map(|c| c.contains("[workspace]"))
            .unwrap_or(false);

        if has_bin_src || manifest_has_bin {
            has_software_evidence = true;
            if lower_paths.contains("src/main.rs") {
                push_unique(&mut entry_points, "src/main.rs");
            }
            for p in &lower_paths {
                if p.starts_with("src/bin/") && p.ends_with(".rs") {
                    push_unique(&mut entry_points, p);
                }
            }
        } else if is_workspace {
            // Check workspace members for binary entry points.
            let any_member_bin = lower_paths
                .iter()
                .any(|p| p.ends_with("/src/main.rs") || p.contains("/src/bin/"));
            if any_member_bin {
                has_software_evidence = true;
                for p in lower_paths.iter().filter(|p| p.ends_with("/src/main.rs")) {
                    push_unique(&mut entry_points, p);
                }
            } else {
                has_library_only_manifest = true;
                warnings.push(
                    "Cargo.toml workspace found, but no binary entry point was identified.".into(),
                );
            }
        } else if lower_paths.contains("src/lib.rs") {
            has_library_only_manifest = true;
            warnings.push(
                "Cargo.toml contains a library (src/lib.rs) with no binary entry point.".into(),
            );
        } else {
            warnings.push("Cargo.toml found without src/main.rs, [[bin]], or src/lib.rs; cannot confirm installability.".into());
        }

        if let Some(cargo) = cargo_text {
            extract_cargo_deps(cargo, &mut dependencies);
        }
    }

    // C / C++
    let has_c_cpp_src = lower_paths.iter().any(|p| {
        p.ends_with(".c")
            || p.ends_with(".cc")
            || p.ends_with(".cpp")
            || p.ends_with(".cxx")
            || p.ends_with(".h")
            || p.ends_with(".hpp")
    });
    if root_names.contains("cmakelists.txt") {
        push_unique_build(&mut build_systems, BuildSystem::CMake);
        push_unique(&mut prerequisites, "cmake, C/C++ compiler");
        if has_c_cpp_src {
            has_software_evidence = true;
            push_unique(&mut languages, detect_c_or_cpp(&lower_paths));
        } else {
            warnings.push("CMakeLists.txt found without recognizable C/C++ source files.".into());
        }
    }
    if root_names.contains("meson.build") {
        push_unique_build(&mut build_systems, BuildSystem::Meson);
        push_unique(&mut prerequisites, "meson, ninja, C/C++ compiler");
        if has_c_cpp_src {
            has_software_evidence = true;
            push_unique(&mut languages, detect_c_or_cpp(&lower_paths));
        }
    }
    if root_names.contains("configure.ac") || root_names.contains("configure") {
        push_unique_build(&mut build_systems, BuildSystem::Autotools);
        if has_c_cpp_src {
            has_software_evidence = true;
            push_unique(&mut languages, detect_c_or_cpp(&lower_paths));
            push_unique(&mut prerequisites, "make, C/C++ compiler");
        }
    }
    if root_names.contains("makefile") {
        let make_text = find_content(&snapshot.file_contents, "Makefile")
            .or_else(|| find_content(&snapshot.file_contents, "makefile"));
        let has_install_target = make_text
            .map(|m| m.lines().any(|l| l.starts_with("install:")))
            .unwrap_or(false);
        if has_c_cpp_src || has_install_target {
            push_unique_build(&mut build_systems, BuildSystem::Make);
            push_unique(&mut prerequisites, "make");
            if has_c_cpp_src {
                has_software_evidence = true;
                push_unique(&mut languages, detect_c_or_cpp(&lower_paths));
            }
        }
    }

    // Python
    if root_names.contains("pyproject.toml") || root_names.contains("setup.py") {
        push_unique(&mut languages, "Python");
        push_unique(&mut prerequisites, "python3 / pip");
        if root_names.contains("pyproject.toml") {
            push_unique_build(&mut build_systems, BuildSystem::PythonPyproject);
            if let Some(py) = find_content(&snapshot.file_contents, "pyproject.toml") {
                if py.contains("[project.scripts]") || py.contains("[tool.poetry.scripts]") {
                    has_software_evidence = true;
                    push_unique(&mut entry_points, "pyproject.toml scripts");
                } else if lower_paths.iter().any(|p| p.ends_with("__main__.py")) {
                    has_software_evidence = true;
                    if let Some(mp) = lower_paths.iter().find(|p| p.ends_with("__main__.py")) {
                        push_unique(&mut entry_points, mp);
                    }
                } else {
                    has_library_only_manifest = true;
                    warnings.push("pyproject.toml found without CLI script entry points; appears to be a library or incomplete project.".into());
                }
                extract_pyproject_deps(py, &mut dependencies);
            } else {
                // Without content we cannot confirm CLI entry points.
                if lower_paths.iter().any(|p| p.ends_with("__main__.py")) {
                    has_software_evidence = true;
                }
            }
        } else {
            push_unique_build(&mut build_systems, BuildSystem::PythonSetupPy);
            if let Some(setup) = find_content(&snapshot.file_contents, "setup.py") {
                if setup.contains("console_scripts") {
                    has_software_evidence = true;
                    push_unique(&mut entry_points, "console_scripts");
                } else {
                    has_library_only_manifest = true;
                }
            }
        }
    } else if root_names.contains("requirements.txt")
        && lower_paths.iter().any(|p| p.ends_with(".py"))
    {
        push_unique(&mut languages, "Python");
        if let Some(req) = find_content(&snapshot.file_contents, "requirements.txt") {
            extract_requirements_deps(req, &mut dependencies);
        }
        if lower_paths
            .iter()
            .any(|p| p.ends_with("__main__.py") || p == "main.py" || p == "app.py")
        {
            has_software_evidence = true;
            if let Some(ep) = lower_paths
                .iter()
                .find(|p| p.ends_with("__main__.py") || *p == "main.py" || *p == "app.py")
            {
                push_unique(&mut entry_points, ep);
            }
            push_unique(&mut prerequisites, "python3 / pip");
        }
    }

    // Go
    if root_names.contains("go.mod") {
        push_unique(&mut languages, "Go");
        push_unique_build(&mut build_systems, BuildSystem::GoModules);
        push_unique(&mut prerequisites, "go toolchain");
        let has_go_main = lower_paths.contains("main.go")
            || lower_paths
                .iter()
                .any(|p| p.starts_with("cmd/") && p.ends_with(".go"));
        if has_go_main {
            has_software_evidence = true;
            if lower_paths.contains("main.go") {
                push_unique(&mut entry_points, "main.go");
            }
            for p in lower_paths
                .iter()
                .filter(|p| p.starts_with("cmd/") && p.ends_with("main.go"))
            {
                push_unique(&mut entry_points, p);
            }
        } else {
            has_library_only_manifest = true;
            warnings.push(
                "go.mod found without main.go or cmd/ entry point; appears to be a Go library."
                    .into(),
            );
        }
        if let Some(gomod) = find_content(&snapshot.file_contents, "go.mod") {
            extract_go_deps(gomod, &mut dependencies);
        }
    }

    // Node.js / Electron
    if root_names.contains("package.json") {
        push_unique(&mut languages, "JavaScript / Node.js");
        if lower_paths
            .iter()
            .any(|p| p.ends_with(".ts") || p.ends_with(".tsx"))
        {
            push_unique(&mut languages, "TypeScript");
        }
        let build_sys = if root_names.contains("pnpm-lock.yaml") {
            BuildSystem::NodePnpm
        } else if root_names.contains("yarn.lock") {
            BuildSystem::NodeYarn
        } else {
            BuildSystem::NodeNpm
        };
        push_unique_build(&mut build_systems, build_sys);
        push_unique(&mut prerequisites, "node / npm");

        let electron_structure = lower_paths.iter().any(|p| {
            p.starts_with("electron/")
                || p.starts_with("src/main-process/")
                || p.starts_with("forge.config.")
                || p.starts_with("electron-builder.")
                || p == "electron.vite.config.ts"
                || p == "electron.vite.config.js"
                || p == "electron.vite.config.mjs"
                || p == "script/build"
                || p.starts_with("resources/atom.")
        });

        let mut pkg_has_electron_version = false;
        let mut pkg_has_electron_dep = false;
        let mut pkg_has_electron_script = false;
        let mut pkg_has_electron_build_cfg = false;

        if let Some(pkg_json) = find_content(&snapshot.file_contents, "package.json") {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(pkg_json) {
                let has_bin = parsed.get("bin").is_some_and(|v| {
                    !v.is_null() && !(v.is_object() && v.as_object().is_some_and(|o| o.is_empty()))
                });
                let has_start = parsed.get("scripts").and_then(|s| s.get("start")).is_some();
                let main_field = parsed
                    .get("main")
                    .and_then(|m| m.as_str())
                    .filter(|s| !s.trim().is_empty());

                let has_dep = |pred: &dyn Fn(&str) -> bool| -> bool {
                    ["dependencies", "devDependencies", "optionalDependencies"]
                        .iter()
                        .filter_map(|key| parsed.get(*key).and_then(|d| d.as_object()))
                        .any(|map| map.keys().any(|k| pred(&k.to_ascii_lowercase())))
                };

                pkg_has_electron_dep = has_dep(&|k| {
                    k == "electron"
                        || k == "electron-prebuilt"
                        || k == "electron-builder"
                        || k == "electron-packager"
                        || k == "electron-vite"
                        || k == "electron-forge"
                        || k == "electron-chromedriver"
                        || k.starts_with("@electron/")
                        || k.starts_with("@electron-forge/")
                });

                pkg_has_electron_version = parsed
                    .get("electronVersion")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
                    || parsed
                        .get("engines")
                        .and_then(|e| e.get("electron"))
                        .is_some();

                pkg_has_electron_script = parsed
                    .get("scripts")
                    .and_then(|s| s.as_object())
                    .is_some_and(|scripts| {
                        scripts.iter().any(|(name, cmd)| {
                            let n = name.to_ascii_lowercase();
                            let c = cmd.as_str().unwrap_or_default().to_ascii_lowercase();
                            c.contains("electron")
                                || c.contains("electron-builder")
                                || c.contains("electron-forge")
                                || matches!(
                                    n.as_str(),
                                    "electron"
                                        | "electron:dev"
                                        | "electron:build"
                                        | "build:electron"
                                )
                        })
                    });

                pkg_has_electron_build_cfg = parsed.get("build").is_some_and(|b| {
                    b.is_object()
                        && (b.get("appId").is_some()
                            || b.get("productName").is_some()
                            || b.get("electronVersion").is_some())
                });

                let main_looks_electron = main_field.is_some_and(|m| {
                    let ml = m.to_ascii_lowercase();
                    ml.contains("electron")
                        || ml.contains("main-process/")
                        || ml.contains("main.js")
                        || ml.contains("main.ts")
                        || ml.contains("main.cjs")
                        || ml.contains("main.mjs")
                        || ml.ends_with("/start.js")
                        || ml.ends_with("/start.ts")
                });

                let electron_signal_count = usize::from(pkg_has_electron_dep)
                    + usize::from(pkg_has_electron_version)
                    + usize::from(pkg_has_electron_script)
                    + usize::from(pkg_has_electron_build_cfg)
                    + usize::from(electron_structure)
                    + usize::from(main_looks_electron);

                is_electron_app = pkg_has_electron_version
                    || (pkg_has_electron_dep && electron_signal_count >= 2)
                    || (electron_structure && main_looks_electron)
                    || (pkg_has_electron_build_cfg && pkg_has_electron_script);

                if is_electron_app {
                    has_software_evidence = true;
                    push_unique(&mut prerequisites, "Electron desktop runtime");
                    if let Some(main_entry) = main_field {
                        push_unique(&mut entry_points, main_entry);
                    } else if lower_paths.contains("src/main-process/start.js") {
                        push_unique(&mut entry_points, "src/main-process/start.js");
                    } else if lower_paths.contains("src/main-process/main.js") {
                        push_unique(&mut entry_points, "src/main-process/main.js");
                    } else if lower_paths.contains("electron/main.js") {
                        push_unique(&mut entry_points, "electron/main.js");
                    } else if lower_paths.contains("electron/main.ts") {
                        push_unique(&mut entry_points, "electron/main.ts");
                    } else if lower_paths.contains("src/main/index.ts") {
                        push_unique(&mut entry_points, "src/main/index.ts");
                    } else {
                        push_unique(&mut entry_points, "Electron application");
                    }
                    if has_bin {
                        push_unique(&mut entry_points, "package.json bin");
                    }
                } else if has_bin {
                    has_software_evidence = true;
                    push_unique(&mut entry_points, "package.json bin");
                } else if has_start {
                    has_software_evidence = true;
                    push_unique(&mut entry_points, "npm start");
                } else {
                    has_library_only_manifest = true;
                    warnings.push("package.json found without a `bin`, `start`, or Electron desktop entry point; not confirmed as an executable app.".into());
                }

                if let Some(deps) = parsed.get("dependencies").and_then(|d| d.as_object()) {
                    for (dep, ver) in deps.iter().take(20) {
                        dependencies.push(DependencySummary {
                            ecosystem: "npm".into(),
                            name: dep.clone(),
                            requirement: ver.as_str().map(str::to_string),
                        });
                    }
                }
            } else {
                warnings.push("package.json could not be parsed as valid JSON.".into());
            }
        } else if electron_structure {
            is_electron_app = true;
            has_software_evidence = true;
            push_unique(&mut prerequisites, "Electron desktop runtime");
            if lower_paths.contains("src/main-process/start.js") {
                push_unique(&mut entry_points, "src/main-process/start.js");
            } else if lower_paths.contains("src/main-process/main.js") {
                push_unique(&mut entry_points, "src/main-process/main.js");
            } else {
                push_unique(&mut entry_points, "Electron application structure");
            }
        }
        let _ = (
            pkg_has_electron_version,
            pkg_has_electron_dep,
            pkg_has_electron_script,
            pkg_has_electron_build_cfg,
        );
    }

    // Java / Kotlin
    let has_java_kotlin = lower_paths
        .iter()
        .any(|p| p.ends_with(".java") || p.ends_with(".kt") || p.ends_with(".kts"));
    if root_names.contains("build.gradle") || root_names.contains("build.gradle.kts") {
        push_unique_build(&mut build_systems, BuildSystem::Gradle);
        push_unique(&mut prerequisites, "JDK / Gradle");
        if lower_paths.iter().any(|p| p.ends_with(".kt")) {
            push_unique(&mut languages, "Kotlin");
        }
        if lower_paths.iter().any(|p| p.ends_with(".java")) {
            push_unique(&mut languages, "Java");
        }
        if has_java_kotlin {
            has_software_evidence = true;
        }
    } else if root_names.contains("pom.xml") {
        push_unique_build(&mut build_systems, BuildSystem::Maven);
        push_unique(&mut prerequisites, "JDK / Maven");
        push_unique(&mut languages, "Java");
        if has_java_kotlin {
            has_software_evidence = true;
        }
    }

    let gitignore_template_count = files
        .iter()
        .filter(|f| {
            let l = f.path.to_ascii_lowercase();
            l.ends_with(".gitignore") && l != ".gitignore"
        })
        .count();
    let is_gitignore_templates = gitignore_template_count >= 3
        || (gitignore_template_count >= 1 && meta.name.to_ascii_lowercase().contains("gitignore"));

    // 3. Detect configuration / dotfiles, personalization / assets, and documentation.
    for file in &files {
        let lower = file.path.to_ascii_lowercase();
        let file_name = lower.rsplit('/').next().unwrap_or(&lower);

        if !is_software_support_asset(&lower) && is_config_or_dotfile(&lower, file_name) {
            config_matches += 1;
            if is_strong_dotfile_path(&lower, file_name) {
                strong_config_matches += 1;
            }
        }
        if is_asset_file(&lower, file_name) {
            asset_matches += 1;
            if !is_software_support_asset(&lower) {
                standalone_asset_matches += 1;
            }
        }
        if is_doc_file(&lower, file_name) {
            doc_matches += 1;
        }
    }

    let dotfile_topic = meta.topics.iter().any(|t| {
        let tl = t.to_ascii_lowercase();
        matches!(
            tl.as_str(),
            "dotfiles" | "rice" | "config" | "neovim-config" | "hyprland" | "i3" | "sway"
        )
    });

    if is_gitignore_templates
        || (config_matches > 0
            && (strong_config_matches > 0 || dotfile_topic || config_matches >= 2))
    {
        has_config_evidence = true;
    }

    // Android app detection (Gradle / AndroidManifest.xml).
    let is_android_app = lower_paths
        .iter()
        .any(|p| p.ends_with("androidmanifest.xml"));
    if is_android_app {
        has_software_evidence = true;
        push_unique(&mut prerequisites, "Android SDK / JDK");
        push_unique(&mut entry_points, "AndroidManifest.xml");
    }

    let asset_topic = meta.topics.iter().any(|t| {
        let tl = t.to_ascii_lowercase();
        matches!(
            tl.as_str(),
            "wallpaper"
                | "wallpapers"
                | "theme"
                | "themes"
                | "icons"
                | "icon-pack"
                | "fonts"
                | "colorscheme"
                | "color-scheme"
                | "catppuccin"
                | "gruvbox"
                | "dracula"
        )
    });
    if asset_topic
        || standalone_asset_matches >= 2
        || (asset_matches >= 1
            && !has_software_evidence
            && !has_config_evidence
            && files.len() <= 3)
        || (asset_matches >= 2 && !has_software_evidence)
    {
        has_asset_evidence = true;
    }

    let non_noise_count = files.len().saturating_sub(meta_repo_noise_count(&files));
    if doc_matches > 0
        && (doc_matches == non_noise_count
            || (!has_software_evidence
                && !has_config_evidence
                && !asset_topic
                && doc_matches * 10 >= non_noise_count * 7))
    {
        has_docs_evidence = true;
    }

    // Shell scripts: only treat as installable software when not dominated by dotfiles,
    // personalization assets, or documentation.
    let sh_files: Vec<&RepoFileEntry> = files
        .iter()
        .copied()
        .filter(|f| {
            let l = f.path.to_ascii_lowercase();
            l.ends_with(".sh") || l.ends_with(".bash") || l.ends_with(".zsh")
        })
        .collect();
    if !sh_files.is_empty()
        && !has_software_evidence
        && !has_config_evidence
        && !has_asset_evidence
        && !has_docs_evidence
    {
        let has_app_sh = sh_files.iter().any(|f| {
            let l = f.path.to_ascii_lowercase();
            f.executable
                || (!l.contains("install") && !l.contains("setup") && !l.contains("bootstrap"))
        });
        if has_app_sh {
            push_unique(&mut languages, "Shell");
            if build_systems.is_empty() {
                push_unique_build(&mut build_systems, BuildSystem::ShellScript);
            }
            if let Some(ep) = sh_files.first() {
                push_unique(&mut entry_points, &ep.path);
            }
            has_software_evidence = true;
        }
    }

    // 4. Analyze release artifacts & compatibility.
    let (
        available_releases,
        release_date,
        release_artifacts,
        selected_artifact,
        supported_architectures,
    ) = analyze_release_artifacts(
        &snapshot.latest_release,
        &snapshot.target_os,
        &snapshot.target_arch,
        &mut limitations,
        &mut security_evidence,
        &mut warnings,
    );

    let has_prebuilt_release = release_artifacts
        .iter()
        .any(|a| !is_source_or_meta_asset(&a.name));

    // Check for unexpected executables in asset/config repos.
    // Legitimate shell setup scripts in dotfiles repositories (e.g., bootstrap.sh, brew.sh)
    // are expected and must NOT be flagged purely for having executable permissions.
    if (has_asset_evidence || has_config_evidence)
        && !has_software_evidence
        && !has_prebuilt_release
    {
        for f in &files {
            let lower = f.path.to_ascii_lowercase();
            let file_name = lower.rsplit('/').next().unwrap_or(&lower);
            let is_binary_exec = lower.ends_with(".exe")
                || lower.ends_with(".dll")
                || lower.ends_with(".so")
                || lower.ends_with(".dylib")
                || lower.ends_with(".bin")
                || lower.ends_with(".appimage")
                || lower.ends_with(".elf")
                || lower.ends_with(".msi");
            let is_expected_dotfile_script =
                has_config_evidence && is_legitimate_dotfile_script(&lower, file_name);
            if is_binary_exec || (f.executable && !is_expected_dotfile_script) {
                unexpected_executables.push(f.path.clone());
            }
        }
    }

    // 5. Inspect scripts & README for dangerous install patterns and security-training notices.
    inspect_scripts_for_risks(
        &snapshot.file_contents,
        &mut security_evidence,
        &mut warnings,
    );
    inspect_security_training_notices(
        meta,
        &snapshot.file_contents,
        &mut security_evidence,
        &mut warnings,
    );

    if is_electron_app {
        warnings.push(
            "Detected Electron desktop application architecture. Electron desktop builds typically target desktop OSes rather than Android/Termux unless specifically packaged.".into(),
        );
    }

    // 6. Classify repository category using weighted primary indicators (avoid over-using Mixed).
    let mut detected_categories = Vec::new();
    if has_opm_manifest && has_prebuilt_release {
        detected_categories.push(RepoCategory::OpmPackage);
    }
    if has_prebuilt_release {
        detected_categories.push(RepoCategory::PrebuiltSoftware);
    }
    if has_software_evidence {
        detected_categories.push(RepoCategory::SoftwareProject);
    }
    if has_config_evidence {
        detected_categories.push(RepoCategory::Configuration);
    }
    if has_asset_evidence {
        detected_categories.push(RepoCategory::AssetsAndPersonalization);
    }
    if has_docs_evidence && detected_categories.is_empty() {
        detected_categories.push(RepoCategory::DocumentationOnly);
    }

    let (category, secondary_categories, confidence) = if is_empty {
        (RepoCategory::Empty, Vec::new(), Confidence::High)
    } else if matches!(snapshot.tree, InspectionData::Unavailable(_)) && !has_prebuilt_release {
        (RepoCategory::Unsuitable, Vec::new(), Confidence::Low)
    } else if detected_categories.is_empty() {
        if has_docs_evidence {
            (
                RepoCategory::DocumentationOnly,
                Vec::new(),
                Confidence::High,
            )
        } else {
            (RepoCategory::Unsuitable, Vec::new(), Confidence::Low)
        }
    } else if has_opm_manifest && has_prebuilt_release {
        let secondary: Vec<_> = detected_categories
            .into_iter()
            .filter(|c| *c != RepoCategory::OpmPackage)
            .collect();
        (RepoCategory::OpmPackage, secondary, Confidence::High)
    } else {
        let has_code_or_bin = detected_categories.contains(&RepoCategory::SoftwareProject)
            || detected_categories.contains(&RepoCategory::PrebuiltSoftware);
        let has_non_code = detected_categories.contains(&RepoCategory::Configuration)
            || detected_categories.contains(&RepoCategory::AssetsAndPersonalization);

        let substantial_mixed = (has_code_or_bin
            && has_non_code
            && ((dotfile_topic && has_config_evidence)
                || (asset_topic && has_asset_evidence)
                || (!is_electron_app && (has_config_evidence || standalone_asset_matches >= 2))))
            || (detected_categories.contains(&RepoCategory::Configuration)
                && detected_categories.contains(&RepoCategory::AssetsAndPersonalization)
                && standalone_asset_matches >= 2);

        if substantial_mixed {
            let conf = if tree_incomplete {
                Confidence::Medium
            } else {
                Confidence::High
            };
            (RepoCategory::Mixed, detected_categories, conf)
        } else if detected_categories.contains(&RepoCategory::PrebuiltSoftware) {
            let sec: Vec<_> = detected_categories
                .into_iter()
                .filter(|c| *c != RepoCategory::PrebuiltSoftware)
                .collect();
            let conf = if tree_incomplete {
                Confidence::Medium
            } else {
                Confidence::High
            };
            (RepoCategory::PrebuiltSoftware, sec, conf)
        } else if detected_categories.contains(&RepoCategory::SoftwareProject) {
            let sec: Vec<_> = detected_categories
                .into_iter()
                .filter(|c| *c != RepoCategory::SoftwareProject)
                .collect();
            let conf = if tree_incomplete || (entry_points.is_empty() && build_systems.is_empty()) {
                Confidence::Medium
            } else {
                Confidence::High
            };
            (RepoCategory::SoftwareProject, sec, conf)
        } else if detected_categories.contains(&RepoCategory::Configuration) {
            let sec: Vec<_> = detected_categories
                .into_iter()
                .filter(|c| *c != RepoCategory::Configuration)
                .collect();
            let conf = if tree_incomplete {
                Confidence::Medium
            } else {
                Confidence::High
            };
            (RepoCategory::Configuration, sec, conf)
        } else if detected_categories.contains(&RepoCategory::AssetsAndPersonalization) {
            let conf = if tree_incomplete {
                Confidence::Medium
            } else {
                Confidence::High
            };
            (RepoCategory::AssetsAndPersonalization, Vec::new(), conf)
        } else if has_docs_evidence {
            (
                RepoCategory::DocumentationOnly,
                Vec::new(),
                if tree_incomplete {
                    Confidence::Medium
                } else {
                    Confidence::High
                },
            )
        } else {
            (RepoCategory::Unsuitable, Vec::new(), Confidence::Low)
        }
    };

    // 7. Determine maintenance status.
    let maintenance_status = evaluate_maintenance(
        meta,
        &snapshot.latest_commit_date,
        release_date.as_deref(),
        snapshot.reference_date.as_deref(),
        &snapshot.tree,
        &mut warnings,
        &mut security_evidence,
    );

    // 8. Gather advisories & Dependabot alerts.
    let mut advisory_check_unavailable = false;
    match &snapshot.advisories {
        InspectionData::Available(list) => all_advisories.extend(list.iter().cloned()),
        InspectionData::Partial { data, reason } => {
            partial_analysis = true;
            advisory_check_unavailable = true;
            all_advisories.extend(data.iter().cloned());
            limitations.push(format!("GitHub Security Advisories partial: {reason}"));
        }
        InspectionData::Unavailable(reason) => {
            partial_analysis = true;
            advisory_check_unavailable = true;
            limitations.push(format!("GitHub Security Advisories unavailable: {reason}"));
        }
        InspectionData::NotChecked => {
            partial_analysis = true;
            advisory_check_unavailable = true;
            limitations.push("GitHub Security Advisories were not checked.".into());
        }
    }
    match &snapshot.dependabot_alerts {
        InspectionData::Available(list) => all_advisories.extend(list.iter().cloned()),
        InspectionData::Partial { data, reason } => {
            partial_analysis = true;
            all_advisories.extend(data.iter().cloned());
            limitations.push(format!("Dependabot vulnerability data partial: {reason}"));
        }
        InspectionData::Unavailable(reason) => {
            partial_analysis = true;
            limitations.push(format!(
                "Dependabot vulnerability data unavailable: {reason}"
            ));
        }
        InspectionData::NotChecked => {}
    }

    if advisory_check_unavailable && maintenance_status.is_archived() {
        security_evidence.push(EvidenceItem {
            kind: "unverified_advisories",
            detail: "GitHub Security Advisories could not be checked; archived maintenance warning does not imply a clean security scan.".into(),
        });
    }

    if !all_advisories.is_empty() {
        for adv in &all_advisories {
            let id_label = adv.cve_id.as_deref().unwrap_or(&adv.id);
            security_evidence.push(EvidenceItem {
                kind: "advisory",
                detail: format!("{id_label} ({}): {}", adv.severity, adv.summary),
            });
        }
    }

    if !unexpected_executables.is_empty() {
        security_evidence.push(EvidenceItem {
            kind: "unexpected_executable",
            detail: format!(
                "Unexpected executable file(s) in non-software repository: {}",
                unexpected_executables.join(", ")
            ),
        });
        warnings.push(
            "Repository looks like configuration/assets but contains executable files.".into(),
        );
    }

    // 9. Determine installation strategy.
    let install_strategy = select_install_strategy(
        category,
        has_opm_manifest,
        has_software_evidence,
        &build_systems,
        entry_points.first().cloned(),
        selected_artifact.as_ref(),
        &snapshot.file_contents,
    );

    // 10. Determine security status & check for blocking integrity conditions.
    let mut blocked_reason: Option<String> = None;

    // Check for conflicting checksum metadata across release assets.
    if let Some(selected) = &selected_artifact {
        if let InspectionData::Available(Some(rel)) = &snapshot.latest_release {
            if let Ok(Some(cs_asset)) = find_checksum_asset(&rel.assets, &selected.name) {
                if let Some(raw_cs) = snapshot.file_contents.get(&cs_asset.name) {
                    if let Some(raw_digest) = rel
                        .assets
                        .iter()
                        .find(|a| a.name == selected.name)
                        .and_then(|a| a.digest.as_deref())
                    {
                        if let (Ok(from_file), Ok(from_digest)) = (
                            crate::self_update::parse_checksum_file(raw_cs, &selected.name),
                            parse_provider_digest(raw_digest),
                        ) {
                            if from_file != from_digest {
                                blocked_reason = Some(format!(
                                    "Conflicting SHA-256 checksums for {}: checksum asset disagrees with GitHub digest.",
                                    selected.name
                                ));
                                security_evidence.push(EvidenceItem {
                                    kind: "integrity_conflict",
                                    detail: blocked_reason.clone().unwrap(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let has_script_risk = security_evidence.iter().any(|e| e.kind == "install_script");
    let has_training_app = security_evidence
        .iter()
        .any(|e| e.kind == "intentionally_vulnerable");
    let has_unexpected_exec = security_evidence
        .iter()
        .any(|e| e.kind == "unexpected_executable");
    let unverified_binary = matches!(
        install_strategy,
        InstallStrategy::UnverifiedPrebuiltRelease { .. }
    );

    if unverified_binary {
        security_evidence.push(EvidenceItem {
            kind: "missing_checksum",
            detail: "Selected release artifact has no SHA-256 checksum or provider digest.".into(),
        });
        warnings.push("Prebuilt release artifact lacks a SHA-256 checksum.".into());
    }

    let security_status = if blocked_reason.is_some() {
        SecurityStatus::Blocked
    } else if !all_advisories.is_empty() {
        SecurityStatus::KnownVulnerability
    } else if has_training_app || has_script_risk || has_unexpected_exec {
        SecurityStatus::SecurityWarning
    } else if unverified_binary
        || tree_incomplete
        || matches!(
            maintenance_status,
            MaintenanceStatus::InsufficientInspection { .. }
                | MaintenanceStatus::TemporarilyUnavailable { .. }
        )
        || (advisory_check_unavailable
            && !matches!(maintenance_status, MaintenanceStatus::Archived { .. }))
    {
        SecurityStatus::Unverified
    } else if matches!(
        maintenance_status,
        MaintenanceStatus::Archived { .. }
            | MaintenanceStatus::RestrictedPermissions { .. }
            | MaintenanceStatus::Stale { .. }
            | MaintenanceStatus::Unclear { .. }
    ) {
        SecurityStatus::MaintenanceWarning
    } else {
        SecurityStatus::NoKnownIssuesFound
    };

    // 11. Suitability & human-readable explanation.
    let (suitability, suitability_reason) = evaluate_suitability(
        category,
        security_status,
        has_library_only_manifest,
        has_prebuilt_release,
        selected_artifact.as_ref(),
        &install_strategy,
        &snapshot.target_os,
        &snapshot.target_arch,
        blocked_reason.as_deref(),
        &supported_architectures,
    );

    let requires_acknowledgement = security_status.requires_acknowledgement()
        || maintenance_status.is_archived()
        || matches!(
            install_strategy,
            InstallStrategy::UnverifiedPrebuiltRelease { .. }
                | InstallStrategy::GuidedSourceBuild { .. }
        );

    // Warn on archived repos explicitly without falsely claiming maliciousness.
    if maintenance_status.is_archived() {
        warnings.insert(
            0,
            "ARCHIVED REPOSITORY: Upstream development and maintenance have stopped. Archival does not mean the software is malicious, but unpatched security flaws may exist.".into(),
        );
    }

    if let Some(reason) = blocked_reason {
        warnings.insert(0, format!("BLOCKED: {reason}"));
    }

    let has_training_app = security_evidence
        .iter()
        .any(|e| e.kind == "intentionally_vulnerable");

    let subtype = if has_training_app {
        Some("Intentionally vulnerable training application".into())
    } else if is_electron_app {
        Some("Electron desktop application".into())
    } else if is_android_app {
        Some("Android application".into())
    } else if is_gitignore_templates {
        Some("Configuration / gitignore template collection".into())
    } else if category == RepoCategory::Configuration {
        Some("Configuration / dotfiles repository".into())
    } else if category == RepoCategory::AssetsAndPersonalization {
        let lower_all_screenshots = files.iter().any(|f| {
            let l = f.path.to_ascii_lowercase();
            l.contains("screenshot")
        });
        let has_theme_signal = meta.topics.iter().any(|t| {
            let tl = t.to_ascii_lowercase();
            tl.contains("theme") || tl.contains("colorscheme") || tl.contains("icon")
        }) || files.iter().any(|f| {
            let l = f.path.to_ascii_lowercase();
            l.ends_with(".theme") || l.ends_with(".colors") || l.ends_with(".rasi")
        });
        if has_theme_signal {
            Some("Theme / customization repository".into())
        } else if lower_all_screenshots {
            Some("Screenshot / image collection".into())
        } else {
            Some("Wallpaper / asset repository".into())
        }
    } else if has_library_only_manifest && !has_software_evidence {
        Some("Library (no standalone executable)".into())
    } else if has_software_evidence
        && entry_points.iter().any(|e| {
            e.contains("bin")
                || e == "src/main.rs"
                || e == "main.go"
                || e.contains("cmd/")
                || e.contains("scripts")
        })
    {
        Some("CLI / command-line tool".into())
    } else {
        None
    };

    RepositoryAnalysis {
        owner,
        name,
        description: meta.description.clone(),
        category,
        secondary_categories,
        subtype,
        confidence,
        languages,
        build_systems,
        entry_points,
        dependencies,
        prerequisites,
        available_releases,
        release_date,
        release_artifacts,
        selected_artifact,
        supported_architectures,
        install_strategy,
        suitability,
        suitability_reason,
        maintenance_status,
        security_status,
        security_evidence,
        advisories: all_advisories,
        warnings,
        limitations,
        partial_analysis,
        requires_acknowledgement,
    }
}

fn evaluate_maintenance(
    meta: &RepositoryMetadata,
    latest_commit: &InspectionData<Option<String>>,
    latest_release_date: Option<&str>,
    reference_date: Option<&str>,
    tree: &InspectionData<Vec<RepoFileEntry>>,
    warnings: &mut Vec<String>,
    security_evidence: &mut Vec<EvidenceItem>,
) -> MaintenanceStatus {
    let commit_date = match latest_commit {
        InspectionData::Available(Some(d)) => Some(crate::self_update::format_release_date(d)),
        _ => meta
            .pushed_at
            .as_deref()
            .map(crate::self_update::format_release_date),
    };
    let rel_date = latest_release_date.map(crate::self_update::format_release_date);

    if meta.archived {
        security_evidence.push(EvidenceItem {
            kind: "archived",
            detail: format!(
                "Repository is marked archived on GitHub (last commit: {}, last release: {}).",
                commit_date.as_deref().unwrap_or("unknown"),
                rel_date.as_deref().unwrap_or("none")
            ),
        });
        return MaintenanceStatus::Archived {
            last_commit: commit_date,
            last_release: rel_date,
        };
    }

    if meta.disabled {
        security_evidence.push(EvidenceItem {
            kind: "disabled",
            detail: "Repository is marked disabled on GitHub.".into(),
        });
        return MaintenanceStatus::TemporarilyUnavailable {
            detail: "Repository is currently disabled on GitHub.".into(),
        };
    }

    if let Some(note) = &meta.restriction_note {
        security_evidence.push(EvidenceItem {
            kind: "restricted",
            detail: format!(
                "Contribution permissions are restricted ({note}). This alone does not prove the software is unsafe."
            ),
        });
        return MaintenanceStatus::RestrictedPermissions {
            detail: note.clone(),
        };
    }

    if matches!(tree, InspectionData::Unavailable(_)) {
        return MaintenanceStatus::InsufficientInspection {
            detail: "Repository contents could not be inspected sufficiently.".into(),
        };
    }

    if let Some(date) = commit_date.as_deref().or(rel_date.as_deref()) {
        let today = current_utc_date();
        if let Some(months) = months_between(date, reference_date.unwrap_or(&today)) {
            if months >= 24 {
                warnings.push(format!(
                    "No recent commits/releases detected in roughly {months} months."
                ));
                security_evidence.push(EvidenceItem {
                    kind: "stale",
                    detail: format!("Last recorded activity was {date} (~{months} months ago)."),
                });
                return MaintenanceStatus::Stale {
                    last_commit: commit_date,
                    last_release: rel_date,
                    months_inactive: months,
                };
            }
        }
        MaintenanceStatus::Active {
            last_commit: commit_date,
            last_release: rel_date,
        }
    } else {
        MaintenanceStatus::Unclear {
            detail: "No commit or release timestamp was available.".into(),
        }
    }
}

fn evaluate_suitability(
    category: RepoCategory,
    security_status: SecurityStatus,
    library_only: bool,
    has_prebuilt_release: bool,
    selected_artifact: Option<&ReleaseArtifactInfo>,
    strategy: &InstallStrategy,
    target_os: &str,
    target_arch: &str,
    blocked_reason: Option<&str>,
    supported_architectures: &[String],
) -> (InstallSuitability, String) {
    if security_status == SecurityStatus::Blocked {
        return (
            InstallSuitability::Blocked,
            blocked_reason
                .unwrap_or("A critical integrity or security condition blocks installation.")
                .to_string(),
        );
    }

    match category {
        RepoCategory::Empty => (
            InstallSuitability::NotInstallable,
            "The repository contains no files or installable software.".into(),
        ),
        RepoCategory::DocumentationOnly => (
            InstallSuitability::NotInstallable,
            "The repository only contains documentation; there is no software to install.".into(),
        ),
        RepoCategory::AssetsAndPersonalization => (
            InstallSuitability::NotInstallable,
            "The repository contains personalization/media assets (e.g., wallpapers, themes, fonts, icons), not an installable application.".into(),
        ),
        RepoCategory::Configuration => (
            InstallSuitability::NotInstallable,
            "The repository contains configuration files / dotfiles. OPM will not silently overwrite personal configuration files.".into(),
        ),
        RepoCategory::Unsuitable => {
            if library_only {
                (
                    InstallSuitability::NotInstallable,
                    "A project manifest was found, but it appears to define a library without a standalone executable or supported installation path.".into(),
                )
            } else {
                (
                    InstallSuitability::NotInstallable,
                    "No recognizable software build system, executable entry point, or compatible release artifact was found.".into(),
                )
            }
        }
        _ => match strategy {
            InstallStrategy::OpmNativeRelease { .. } => {
                if security_status.requires_acknowledgement() {
                    (
                        InstallSuitability::RequiresReview,
                        "OPM-native package is available, but maintenance/security warnings require acknowledgement.".into(),
                    )
                } else {
                    (
                        InstallSuitability::ReadyNativeOpm,
                        "Verified OPM-native release artifact matches this host platform.".into(),
                    )
                }
            }
            InstallStrategy::VerifiedPrebuiltRelease { .. } => {
                if security_status.requires_acknowledgement() {
                    (
                        InstallSuitability::RequiresReview,
                        "A compatible verified prebuilt release is available, but warnings require review.".into(),
                    )
                } else {
                    (
                        InstallSuitability::ReadyPrebuilt,
                        "A compatible prebuilt release artifact with SHA-256 checksum is available.".into(),
                    )
                }
            }
            InstallStrategy::UnverifiedPrebuiltRelease { .. } => (
                InstallSuitability::RequiresReview,
                "A compatible prebuilt binary was found, but it lacks a SHA-256 checksum.".into(),
            ),
            InstallStrategy::GuidedSourceBuild { .. } => {
                if has_prebuilt_release && selected_artifact.is_none() {
                    (
                        InstallSuitability::RequiresReview,
                        format!(
                            "Prebuilt releases exist for other platforms ({}) but not {target_os}-{target_arch}. A source build path was detected.",
                            if supported_architectures.is_empty() {
                                "unknown".into()
                            } else {
                                supported_architectures.join(", ")
                            }
                        ),
                    )
                } else {
                    (
                        InstallSuitability::ReadySourceBuild,
                        "No compatible prebuilt release was found, but a supported source build system and entry point were identified.".into(),
                    )
                }
            }
            _ => {
                if has_prebuilt_release && selected_artifact.is_none() {
                    (
                        InstallSuitability::NotInstallable,
                        format!(
                            "No compatible release artifact for {target_os}-{target_arch}. Available platforms: {}.",
                            if supported_architectures.is_empty() {
                                "unrecognized".into()
                            } else {
                                supported_architectures.join(", ")
                            }
                        ),
                    )
                } else {
                    (
                        InstallSuitability::NotInstallable,
                        "Insufficient evidence to construct a safe installation path.".into(),
                    )
                }
            }
        },
    }
}

fn select_install_strategy(
    category: RepoCategory,
    has_opm_manifest: bool,
    has_software_evidence: bool,
    build_systems: &[BuildSystem],
    entry_point: Option<String>,
    selected_artifact: Option<&ReleaseArtifactInfo>,
    file_contents: &BTreeMap<String, String>,
) -> InstallStrategy {
    if matches!(
        category,
        RepoCategory::Empty | RepoCategory::DocumentationOnly
    ) {
        return InstallStrategy::None;
    }

    if category == RepoCategory::Configuration {
        return InstallStrategy::ManualConfigurationOnly;
    }

    if category == RepoCategory::AssetsAndPersonalization {
        return InstallStrategy::AssetOnly;
    }

    if let Some(artifact) = selected_artifact {
        if has_opm_manifest {
            return InstallStrategy::OpmNativeRelease {
                asset: artifact.name.clone(),
                has_checksum: artifact.checksum_source.is_some(),
            };
        }
        if let Some(cs) = &artifact.checksum_source {
            return InstallStrategy::VerifiedPrebuiltRelease {
                asset: artifact.name.clone(),
                checksum_source: cs.clone(),
            };
        }
        return InstallStrategy::UnverifiedPrebuiltRelease {
            asset: artifact.name.clone(),
        };
    }

    if has_software_evidence {
        if let Some(bs) = build_systems
            .iter()
            .find(|b| !matches!(b, BuildSystem::OpmManifest | BuildSystem::Unknown))
        {
            let commands = suggested_build_commands(bs, file_contents);
            if !commands.is_empty() {
                return InstallStrategy::GuidedSourceBuild {
                    build_system: bs.clone(),
                    entry_point,
                    commands,
                };
            }
        }
    }

    InstallStrategy::None
}

fn suggested_build_commands(
    build_system: &BuildSystem,
    _file_contents: &BTreeMap<String, String>,
) -> Vec<String> {
    match build_system {
        BuildSystem::Cargo => vec!["cargo build --release".into()],
        BuildSystem::GoModules => vec!["go build ./...".into()],
        BuildSystem::CMake => vec![
            "cmake -S . -B build -DCMAKE_BUILD_TYPE=Release".into(),
            "cmake --build build".into(),
        ],
        BuildSystem::Meson => vec!["meson setup build".into(), "meson compile -C build".into()],
        BuildSystem::Make => vec!["make".into()],
        BuildSystem::PythonPyproject => vec!["python3 -m pip install .".into()],
        BuildSystem::PythonSetupPy => vec!["python3 -m pip install .".into()],
        BuildSystem::NodeNpm => vec!["npm ci".into(), "npm run build".into()],
        BuildSystem::NodePnpm => vec!["pnpm install --frozen-lockfile".into()],
        BuildSystem::NodeYarn => vec!["yarn install --frozen-lockfile".into()],
        BuildSystem::Gradle => vec!["./gradlew build".into()],
        BuildSystem::Maven => vec!["mvn package".into()],
        // Do not invent commands for arbitrary shell or autotools scripts.
        BuildSystem::ShellScript
        | BuildSystem::Autotools
        | BuildSystem::OpmManifest
        | BuildSystem::Unknown => Vec::new(),
    }
}

fn analyze_release_artifacts(
    latest_release: &InspectionData<Option<DetailedRelease>>,
    target_os: &str,
    target_arch: &str,
    limitations: &mut Vec<String>,
    security_evidence: &mut Vec<EvidenceItem>,
    warnings: &mut Vec<String>,
) -> (
    Option<String>,
    Option<String>,
    Vec<ReleaseArtifactInfo>,
    Option<ReleaseArtifactInfo>,
    Vec<String>,
) {
    let rel = match latest_release {
        InspectionData::Available(Some(r)) => r,
        InspectionData::Partial {
            data: Some(r),
            reason,
        } => {
            limitations.push(format!("Release information partial: {reason}"));
            r
        }
        InspectionData::Available(None) | InspectionData::Partial { data: None, .. } => {
            return (None, None, Vec::new(), None, Vec::new());
        }
        InspectionData::Unavailable(reason) => {
            limitations.push(format!("Release information unavailable: {reason}"));
            return (None, None, Vec::new(), None, Vec::new());
        }
        InspectionData::NotChecked => return (None, None, Vec::new(), None, Vec::new()),
    };

    let version = Some(rel.release.version.clone());
    let release_date = rel
        .release
        .published_at
        .as_deref()
        .map(crate::self_update::format_release_date);

    let mut artifacts = Vec::new();
    let mut supported_arches = Vec::new();

    for asset in &rel.assets {
        if is_source_or_meta_asset(&asset.name) {
            continue;
        }

        let (os, arch) = detect_platform_tokens(&asset.name);
        if let (Some(o), Some(a)) = (os, arch) {
            let label = format!("{o}-{a}");
            if !supported_arches.contains(&label) {
                supported_arches.push(label);
            }
        }

        let compatible = match (os, arch) {
            (Some(o), Some(a)) => o == target_os && a == target_arch,
            _ => false,
        };

        let checksum_source = detect_asset_checksum_source(&rel.assets, asset);
        if compatible && checksum_source.is_none() {
            security_evidence.push(EvidenceItem {
                kind: "artifact_no_checksum",
                detail: format!(
                    "Release artifact '{}' has no checksum or digest.",
                    asset.name
                ),
            });
        }

        artifacts.push(ReleaseArtifactInfo {
            name: asset.name.clone(),
            size: asset.size,
            os: os.map(str::to_string),
            arch: arch.map(str::to_string),
            compatible,
            checksum_source,
            download_url: asset.download_url.clone(),
        });
    }

    let compatible_list: Vec<&ReleaseArtifactInfo> =
        artifacts.iter().filter(|a| a.compatible).collect();

    if compatible_list.len() > 1 {
        warnings.push(format!(
            "Multiple release assets match {target_os}-{target_arch}; review selection carefully."
        ));
    }

    // Prefer verified `.tar.gz` / `.tgz`, then verified any, then `.tar.gz`.
    let mut sorted: Vec<ReleaseArtifactInfo> = compatible_list.into_iter().cloned().collect();
    sorted.sort_by_key(|a| {
        let lower = a.name.to_ascii_lowercase();
        let unverified = usize::from(a.checksum_source.is_none());
        let format_rank = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            0
        } else if lower.ends_with(".zip") {
            2
        } else {
            1
        };
        (unverified, format_rank, a.name.clone())
    });

    let selected = sorted.into_iter().next();
    (version, release_date, artifacts, selected, supported_arches)
}

fn detect_asset_checksum_source(
    assets: &[UpstreamReleaseAsset],
    asset: &UpstreamReleaseAsset,
) -> Option<String> {
    let has_file = find_checksum_asset(assets, &asset.name).ok().flatten();
    let has_digest = asset
        .digest
        .as_deref()
        .is_some_and(|d| parse_provider_digest(d).is_ok());
    match (has_file, has_digest) {
        (Some(cs), true) => Some(format!("{} + digest", cs.name)),
        (Some(cs), false) => Some(cs.name),
        (None, true) => Some("release digest".into()),
        (None, false) => None,
    }
}

fn is_source_or_meta_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".sha256")
        || lower.ends_with(".sha512")
        || lower.ends_with(".sig")
        || lower.ends_with(".asc")
        || lower.ends_with(".toml")
        || lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.ends_with(".json")
        || lower == "sha256sums"
        || lower == "checksums"
}

fn detect_platform_tokens(name: &str) -> (Option<&'static str>, Option<&'static str>) {
    let lower = name.to_ascii_lowercase();
    let base = lower
        .strip_suffix(".tar.gz")
        .or_else(|| lower.strip_suffix(".tgz"))
        .or_else(|| lower.strip_suffix(".tar.xz"))
        .or_else(|| lower.strip_suffix(".zip"))
        .or_else(|| lower.strip_suffix(".exe"))
        .unwrap_or(&lower);
    let normalized = base.replace("x86_64", "x8664").replace("x86-64", "x8664");
    let tokens: Vec<&str> = normalized
        .split(['-', '_', '.'])
        .filter(|t| !t.is_empty())
        .collect();

    let os = if tokens.contains(&"android") {
        Some("android")
    } else if tokens.contains(&"linux") {
        Some("linux")
    } else if tokens.contains(&"macos") || tokens.contains(&"darwin") || tokens.contains(&"apple") {
        Some("macos")
    } else if tokens.contains(&"windows")
        || tokens.contains(&"win64")
        || tokens.contains(&"win32")
        || lower.ends_with(".exe")
    {
        Some("windows")
    } else {
        None
    };

    let arch = if tokens.contains(&"aarch64") || tokens.contains(&"arm64") {
        Some("aarch64")
    } else if tokens.contains(&"x8664") || tokens.contains(&"amd64") {
        Some("x86_64")
    } else if tokens.contains(&"armv7") || tokens.contains(&"arm") {
        Some("arm")
    } else {
        None
    };

    (os, arch)
}

fn inspect_scripts_for_risks(
    file_contents: &BTreeMap<String, String>,
    security_evidence: &mut Vec<EvidenceItem>,
    warnings: &mut Vec<String>,
) {
    let patterns: &[(&str, &str)] = &[
        ("curl ", "Downloads remote content (review before running)"),
        ("wget ", "Downloads remote content (review before running)"),
        ("chmod 777", "Grants world-writable/executable permissions"),
        (
            "rm -rf /",
            "Contains dangerous recursive root deletion command",
        ),
        ("sudo ", "Requests elevated root privileges"),
        ("base64 -d", "Decodes obfuscated base64 payload"),
    ];

    for (path, content) in file_contents {
        let lower_path = path.to_ascii_lowercase();
        let is_script = lower_path.ends_with(".sh")
            || lower_path.ends_with(".bash")
            || lower_path.ends_with(".zsh")
            || lower_path.ends_with("install")
            || lower_path.ends_with("setup");
        if !is_script {
            continue;
        }

        let lower = content.to_ascii_lowercase();
        let pipe_to_shell = (lower.contains("curl ") || lower.contains("wget "))
            && (lower.contains("| sh")
                || lower.contains("|sh")
                || lower.contains("| bash")
                || lower.contains("|bash"));

        if pipe_to_shell {
            security_evidence.push(EvidenceItem {
                kind: "install_script",
                detail: format!("{path}: pipes remote network download directly into a shell"),
            });
            warnings.push(format!(
                "Script '{path}' downloads and pipes directly into a shell."
            ));
            continue;
        }

        for (needle, reason) in patterns {
            if lower.contains(needle) {
                security_evidence.push(EvidenceItem {
                    kind: "install_script",
                    detail: format!("{path}: {reason} (matched `{}`)", needle.trim()),
                });
                break;
            }
        }
    }
}

fn is_config_or_dotfile(lower_path: &str, file_name: &str) -> bool {
    is_strong_dotfile_path(lower_path, file_name)
        || (lower_path.starts_with("config/")
            && matches!(
                file_name,
                "config"
                    | "config.ini"
                    | "config.conf"
                    | "settings.json"
                    | "keybindings.json"
                    | "hyprland.conf"
                    | "kitty.conf"
                    | "alacritty.toml"
                    | "alacritty.yml"
                    | "starship.toml"
                    | "polybar.ini"
                    | "wezterm.lua"
                    | "init.lua"
                    | "init.vim"
            ))
}

fn is_legitimate_dotfile_script(lower_path: &str, file_name: &str) -> bool {
    let script_ext = lower_path.ends_with(".sh")
        || lower_path.ends_with(".bash")
        || lower_path.ends_with(".zsh")
        || lower_path.ends_with(".fish")
        || lower_path.ends_with(".macos")
        || lower_path.ends_with(".osx");
    let known_name = matches!(
        file_name,
        "bootstrap"
            | "bootstrap.sh"
            | "brew.sh"
            | "install"
            | "install.sh"
            | "setup"
            | "setup.sh"
            | "sync.sh"
            | "update.sh"
            | "link.sh"
            | "symlink.sh"
            | "deploy.sh"
            | "dotfiles"
            | ".macos"
            | ".osx"
    );
    let in_scripts_dir = lower_path.starts_with("scripts/")
        || lower_path.starts_with("script/")
        || lower_path.starts_with("bin/");
    known_name || script_ext && (in_scripts_dir || !lower_path.contains('/'))
}

fn is_strong_dotfile_path(lower_path: &str, file_name: &str) -> bool {
    lower_path.starts_with(".config/")
        || lower_path.contains("/.config/")
        || lower_path.starts_with("dotfiles/")
        || lower_path.contains("/dotfiles/")
        || lower_path.ends_with("/i3/config")
        || lower_path.ends_with("/sway/config")
        || lower_path.ends_with("/waybar/config")
        || lower_path.contains("/rofi/")
        || lower_path.starts_with("rofi/")
        || matches!(
            file_name,
            ".aliases"
                | ".bash_profile"
                | ".bash_prompt"
                | ".bashrc"
                | ".curlrc"
                | ".exports"
                | ".functions"
                | ".gdbinit"
                | ".gitconfig"
                | ".gvimrc"
                | ".hushlogin"
                | ".inputrc"
                | ".macos"
                | ".osx"
                | ".path"
                | ".profile"
                | ".screenrc"
                | ".tmux.conf"
                | ".vimrc"
                | ".wgetrc"
                | ".zshenv"
                | ".zshrc"
                | "tmux.conf"
                | "init.vim"
                | "init.lua"
                | "hyprland.conf"
                | "kitty.conf"
                | "alacritty.toml"
                | "alacritty.yml"
                | "starship.toml"
                | "polybar.ini"
                | "wezterm.lua"
        )
}

fn is_software_support_asset(lower_path: &str) -> bool {
    lower_path.starts_with("docs/")
        || lower_path.starts_with("doc/")
        || lower_path.starts_with("public/")
        || lower_path.starts_with("static/")
        || lower_path.starts_with("data/static/")
        || lower_path.starts_with("resources/")
        || lower_path.starts_with("assets/")
        || lower_path.starts_with("images/")
        || lower_path.starts_with("img/")
        || lower_path.starts_with("media/")
        || lower_path.starts_with("branding/")
        || lower_path.starts_with("test/")
        || lower_path.starts_with("tests/")
        || lower_path.starts_with("spec/")
        || lower_path.starts_with("specs/")
        || lower_path.starts_with("fixtures/")
        || lower_path.starts_with("vendor/")
        || lower_path.starts_with("third_party/")
        || lower_path.starts_with("packages/")
        || lower_path.starts_with("examples/")
        || lower_path.starts_with("samples/")
        || lower_path.starts_with(".github/")
        || lower_path.starts_with("screenshots/")
        || lower_path.contains("/docs/")
        || lower_path.contains("/public/")
        || lower_path.contains("/static/")
        || lower_path.contains("/resources/")
        || lower_path.contains("/assets/")
        || lower_path.contains("/images/")
        || lower_path.contains("/screenshots/")
        || lower_path.contains("/spec/")
        || lower_path.contains("/fixtures/")
        || lower_path.contains("/test/")
        || lower_path.contains("/tests/")
}

fn is_asset_file(lower_path: &str, file_name: &str) -> bool {
    let ext_match = lower_path.ends_with(".png")
        || lower_path.ends_with(".jpg")
        || lower_path.ends_with(".jpeg")
        || lower_path.ends_with(".webp")
        || lower_path.ends_with(".svg")
        || lower_path.ends_with(".gif")
        || lower_path.ends_with(".ttf")
        || lower_path.ends_with(".otf")
        || lower_path.ends_with(".woff")
        || lower_path.ends_with(".woff2")
        || lower_path.ends_with(".ico")
        || lower_path.ends_with(".theme")
        || lower_path.ends_with(".colors")
        || lower_path.ends_with(".rasi")
        || lower_path.ends_with(".kvconfig");
    let seg_match = [
        "wallpaper/",
        "wallpapers/",
        "themes/",
        "icons/",
        "fonts/",
        "screenshots/",
        "colorscheme/",
        "colorschemes/",
    ]
    .iter()
    .any(|seg| lower_path.starts_with(seg) || lower_path.contains(&format!("/{seg}")));
    let name_match = file_name.contains("wallpaper") || file_name.contains("colorscheme");
    ext_match || seg_match || name_match
}

fn inspect_security_training_notices(
    meta: &RepositoryMetadata,
    file_contents: &BTreeMap<String, String>,
    security_evidence: &mut Vec<EvidenceItem>,
    warnings: &mut Vec<String>,
) {
    let markers = [
        "intentionally vulnerable",
        "deliberately vulnerable",
        "vulnerable by design",
        "insecure web application",
        "intentionally insecure",
        "deliberately insecure",
        "security training application",
        "owasp juice shop",
        "damn vulnerable",
    ];

    let mut matched_marker: Option<(&str, &str)> = None;

    if let Some(desc) = meta.description.as_deref() {
        let lower = desc.to_ascii_lowercase();
        if let Some(marker) = markers.iter().find(|m| lower.contains(**m)) {
            matched_marker = Some(("repository description", marker));
        }
    }

    if matched_marker.is_none() {
        let repo_lower = meta.name.to_ascii_lowercase();
        if repo_lower == "juice-shop" {
            matched_marker = Some(("repository name", "juice-shop"));
        }
    }

    if matched_marker.is_none() {
        for (path, content) in file_contents {
            let lp = path.to_ascii_lowercase();
            if !(lp == "readme.md" || lp == "readme" || lp == "package.json") {
                continue;
            }
            let lower = content.to_ascii_lowercase();
            if let Some(marker) = markers.iter().find(|m| lower.contains(**m)) {
                matched_marker = Some((path.as_str(), marker));
                break;
            }
        }
    }

    if let Some((source, marker)) = matched_marker {
        security_evidence.push(EvidenceItem {
            kind: "intentionally_vulnerable",
            detail: format!(
                "Intentionally vulnerable security-training application (explicitly described as '{marker}' in {source}). This is distinct from confirmed CVEs, advisories, suspicious install scripts, or malware."
            ),
        });
        warnings.push(
            "INTENTIONALLY VULNERABLE TRAINING APP: Do not expose this application to untrusted networks or use it in production."
                .into(),
        );
    }
}

fn current_utc_date() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn is_doc_file(lower_path: &str, file_name: &str) -> bool {
    lower_path.ends_with(".md")
        || lower_path.ends_with(".rst")
        || lower_path.ends_with(".txt")
        || lower_path.ends_with(".adoc")
        || lower_path.starts_with("docs/")
        || matches!(
            file_name,
            "readme" | "license" | "changelog" | "contributing" | "code_of_conduct"
        )
}

fn meta_repo_noise_count(files: &[&RepoFileEntry]) -> usize {
    files
        .iter()
        .filter(|f| {
            let l = f.path.to_ascii_lowercase();
            l == ".gitignore"
                || l == ".gitattributes"
                || l == ".editorconfig"
                || l == "license"
                || l == "license.md"
                || l.starts_with(".github/")
        })
        .count()
}

fn detect_c_or_cpp(lower_paths: &BTreeSet<String>) -> &'static str {
    if lower_paths.iter().any(|p| {
        p.ends_with(".cpp") || p.ends_with(".cc") || p.ends_with(".cxx") || p.ends_with(".hpp")
    }) {
        "C++"
    } else {
        "C"
    }
}

fn find_content<'a>(contents: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    contents.get(key).map(String::as_str).or_else(|| {
        contents
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    })
}

fn extract_cargo_deps(content: &str, out: &mut Vec<DependencySummary>) {
    let Ok(val) = toml::from_str::<toml::Value>(content) else {
        return;
    };
    if let Some(table) = val.get("dependencies").and_then(|v| v.as_table()) {
        for (name, spec) in table.iter().take(20) {
            let req = spec.as_str().map(str::to_string).or_else(|| {
                spec.get("version")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
            out.push(DependencySummary {
                ecosystem: "cargo".into(),
                name: name.clone(),
                requirement: req,
            });
        }
    }
}

fn extract_pyproject_deps(content: &str, out: &mut Vec<DependencySummary>) {
    let Ok(val) = toml::from_str::<toml::Value>(content) else {
        return;
    };
    if let Some(arr) = val
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(|d| d.as_array())
    {
        for item in arr.iter().take(20) {
            if let Some(s) = item.as_str() {
                out.push(DependencySummary {
                    ecosystem: "python".into(),
                    name: s.to_string(),
                    requirement: None,
                });
            }
        }
    }
}

fn extract_requirements_deps(content: &str, out: &mut Vec<DependencySummary>) {
    for line in content.lines().take(20) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        out.push(DependencySummary {
            ecosystem: "python".into(),
            name: trimmed.to_string(),
            requirement: None,
        });
    }
}

fn extract_go_deps(content: &str, out: &mut Vec<DependencySummary>) {
    let mut in_require = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("require (") {
            in_require = true;
            continue;
        }
        if in_require && trimmed == ")" {
            in_require = false;
            continue;
        }
        let target = if in_require {
            Some(trimmed)
        } else {
            trimmed.strip_prefix("require ")
        };
        if let Some(entry) = target {
            if entry.is_empty() || entry.starts_with("//") {
                continue;
            }
            let mut parts = entry.split_whitespace();
            if let Some(mod_name) = parts.next() {
                if out.len() >= 20 {
                    break;
                }
                out.push(DependencySummary {
                    ecosystem: "go".into(),
                    name: mod_name.to_string(),
                    requirement: parts.next().map(str::to_string),
                });
            }
        }
    }
}

fn months_between(earlier: &str, later: &str) -> Option<u64> {
    let parse = |s: &str| -> Option<(i64, i64)> {
        let d = crate::self_update::format_release_date(s);
        let mut p = d.split('-');
        let y: i64 = p.next()?.parse().ok()?;
        let m: i64 = p.next()?.parse().ok()?;
        Some((y, m))
    };
    let (y1, m1) = parse(earlier)?;
    let (y2, m2) = parse(later)?;
    let diff = (y2 - y1) * 12 + (m2 - m1);
    (diff >= 0).then_some(diff as u64)
}

fn push_unique(vec: &mut Vec<String>, item: impl Into<String>) {
    let s = item.into();
    if !vec.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
        vec.push(s);
    }
}

fn push_unique_build(vec: &mut Vec<BuildSystem>, item: BuildSystem) {
    if !vec.contains(&item) {
        vec.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::UpstreamRelease;

    fn file(path: &str) -> RepoFileEntry {
        RepoFileEntry {
            path: path.into(),
            is_dir: false,
            size: 100,
            executable: false,
        }
    }

    fn exec_file(path: &str) -> RepoFileEntry {
        RepoFileEntry {
            path: path.into(),
            is_dir: false,
            size: 1000,
            executable: true,
        }
    }

    fn base_snapshot(files: Vec<RepoFileEntry>) -> RepositorySnapshot {
        RepositorySnapshot {
            metadata: RepositoryMetadata {
                owner: "example".into(),
                name: "demo".into(),
                description: Some("Demo repository".into()),
                primary_language: None,
                default_branch: "main".into(),
                archived: false,
                disabled: false,
                fork: false,
                empty: files.is_empty(),
                license: Some("MIT".into()),
                topics: Vec::new(),
                homepage: None,
                pushed_at: Some("2026-11-01T00:00:00Z".into()),
                updated_at: Some("2026-11-01T00:00:00Z".into()),
                viewer_can_push: Some(false),
                restriction_note: None,
            },
            tree: InspectionData::Available(files),
            file_contents: BTreeMap::new(),
            latest_release: InspectionData::Available(None),
            latest_commit_date: InspectionData::Available(Some("2026-11-01T00:00:00Z".into())),
            advisories: InspectionData::Available(Vec::new()),
            dependabot_alerts: InspectionData::Available(Vec::new()),
            target_os: "android".into(),
            target_arch: "aarch64".into(),
            reference_date: Some("2026-12-23".into()),
        }
    }

    #[test]
    fn parses_valid_and_rejects_invalid_github_specs() {
        let a = GitHubRepoSpec::parse("Reingl/OPM").unwrap();
        assert_eq!(a.owner, "Reingl");
        assert_eq!(a.repo, "OPM");

        let b = GitHubRepoSpec::parse("https://github.com/Reingl/OPM.git").unwrap();
        assert_eq!(b.full_name(), "Reingl/OPM");

        assert!(GitHubRepoSpec::parse("http://github.com/Reingl/OPM").is_err());
        assert!(GitHubRepoSpec::parse("https://evil.example/a/b").is_err());
        assert!(GitHubRepoSpec::parse("../evil").is_err());
        assert!(GitHubRepoSpec::parse("only-one").is_err());
    }

    #[test]
    fn classifies_rust_binary_project_with_dependencies() {
        let mut snap = base_snapshot(vec![
            file("Cargo.toml"),
            file("src/main.rs"),
            file("README.md"),
        ]);
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n[dependencies]\nclap = \"4\"\n"
                .into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::SoftwareProject);
        assert_eq!(report.confidence, Confidence::High);
        assert!(report.languages.contains(&"Rust".to_string()));
        assert!(report.build_systems.contains(&BuildSystem::Cargo));
        assert_eq!(report.suitability, InstallSuitability::ReadySourceBuild);
        assert_eq!(report.security_status, SecurityStatus::NoKnownIssuesFound);
        assert!(report.dependencies.iter().any(|d| d.name == "clap"));
    }

    #[test]
    fn does_not_treat_library_cargo_toml_as_installable_binary() {
        let mut snap = base_snapshot(vec![file("Cargo.toml"), file("src/lib.rs")]);
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"mylib\"\nversion = \"0.1.0\"\n".into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Unsuitable);
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert!(report.suitability_reason.contains("library"));
    }

    #[test]
    fn classifies_prebuilt_release_and_selects_verified_host_asset() {
        let mut snap = base_snapshot(vec![file("README.md")]);
        snap.latest_release = InspectionData::Available(Some(DetailedRelease {
            release: UpstreamRelease {
                version: "1.2.3".into(),
                title: Some("v1.2.3".into()),
                published_at: Some("2026-12-01T00:00:00Z".into()),
                url: Some("https://github.com/example/demo/releases/tag/v1.2.3".into()),
                release_notes: String::new(),
            },
            assets: vec![
                UpstreamReleaseAsset {
                    name: "demo-1.2.3-linux-aarch64.tar.gz".into(),
                    size: 1000,
                    download_url: "https://github.com/example/demo/releases/download/v1.2.3/demo-linux.tar.gz".into(),
                    content_type: None,
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                },
                UpstreamReleaseAsset {
                    name: "demo-1.2.3-android-aarch64.tar.gz".into(),
                    size: 1000,
                    download_url: "https://github.com/example/demo/releases/download/v1.2.3/demo-android.tar.gz".into(),
                    content_type: None,
                    digest: Some(format!("sha256:{}", "b".repeat(64))),
                },
            ],
        }));

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::PrebuiltSoftware);
        assert_eq!(report.suitability, InstallSuitability::ReadyPrebuilt);
        assert_eq!(
            report.selected_artifact.as_ref().unwrap().name,
            "demo-1.2.3-android-aarch64.tar.gz"
        );
        assert_eq!(report.security_status, SecurityStatus::NoKnownIssuesFound);
    }

    #[test]
    fn rejects_incompatible_release_architecture_without_mixing_linux_and_android() {
        let mut snap = base_snapshot(vec![file("README.md")]);
        snap.latest_release = InspectionData::Available(Some(DetailedRelease {
            release: UpstreamRelease {
                version: "1.0.0".into(),
                title: None,
                published_at: Some("2026-12-01T00:00:00Z".into()),
                url: None,
                release_notes: String::new(),
            },
            assets: vec![UpstreamReleaseAsset {
                name: "demo-1.0.0-linux-x86_64.tar.gz".into(),
                size: 1000,
                download_url:
                    "https://github.com/example/demo/releases/download/v1.0.0/demo.tar.gz".into(),
                content_type: None,
                digest: Some(format!("sha256:{}", "c".repeat(64))),
            }],
        }));

        let report = analyze_repository(&snap);
        assert!(report.selected_artifact.is_none());
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert!(report.suitability_reason.contains("android-aarch64"));
    }

    #[test]
    fn classifies_dotfiles_repository() {
        let snap = base_snapshot(vec![
            file(".zshrc"),
            file(".config/nvim/init.lua"),
            file(".config/hypr/hyprland.conf"),
            file("README.md"),
        ]);

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Configuration);
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert_eq!(
            report.install_strategy,
            InstallStrategy::ManualConfigurationOnly
        );
    }

    #[test]
    fn classifies_wallpapers_and_themes_repository() {
        let mut snap = base_snapshot(vec![
            file("wallpapers/sunset.png"),
            file("wallpapers/night.jpg"),
            file("README.md"),
        ]);
        snap.metadata.topics = vec!["wallpapers".into(), "themes".into()];

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::AssetsAndPersonalization);
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert_eq!(report.install_strategy, InstallStrategy::AssetOnly);
    }

    #[test]
    fn classifies_docs_only_and_empty_repositories() {
        let docs = analyze_repository(&base_snapshot(vec![
            file("README.md"),
            file("docs/guide.md"),
            file("docs/faq.rst"),
        ]));
        assert_eq!(docs.category, RepoCategory::DocumentationOnly);
        assert_eq!(docs.suitability, InstallSuitability::NotInstallable);

        let empty = analyze_repository(&base_snapshot(Vec::new()));
        assert_eq!(empty.category, RepoCategory::Empty);
        assert_eq!(empty.suitability, InstallSuitability::NotInstallable);
    }

    #[test]
    fn classifies_mixed_content_repository() {
        let mut snap = base_snapshot(vec![
            file("Cargo.toml"),
            file("src/main.rs"),
            file(".config/kitty/kitty.conf"),
            file("wallpapers/bg1.png"),
            file("wallpapers/bg2.png"),
        ]);
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"tool\"\nversion = \"1.0.0\"\n".into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Mixed);
        assert!(
            report
                .secondary_categories
                .contains(&RepoCategory::SoftwareProject)
        );
        assert!(
            report
                .secondary_categories
                .contains(&RepoCategory::Configuration)
        );
        assert!(
            report
                .secondary_categories
                .contains(&RepoCategory::AssetsAndPersonalization)
        );
    }

    #[test]
    fn flags_archived_repository_without_falsely_claiming_malicious() {
        let mut snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        snap.metadata.archived = true;
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"old\"\nversion = \"0.1.0\"\n".into(),
        );

        let report = analyze_repository(&snap);
        assert!(report.maintenance_status.is_archived());
        assert_eq!(report.security_status, SecurityStatus::MaintenanceWarning);
        assert!(report.requires_acknowledgement);
        assert!(report.warnings[0].contains("ARCHIVED REPOSITORY"));
        assert!(report.warnings[0].contains("does not mean the software is malicious"));
    }

    #[test]
    fn distinguishes_restricted_permissions_from_unsafe_software() {
        let mut snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        snap.metadata.restriction_note = Some("Issues and PRs restricted to collaborators".into());
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"tool\"\nversion = \"1.0.0\"\n".into(),
        );

        let report = analyze_repository(&snap);
        assert!(matches!(
            report.maintenance_status,
            MaintenanceStatus::RestrictedPermissions { .. }
        ));
        assert_eq!(report.security_status, SecurityStatus::MaintenanceWarning);
        assert!(
            report
                .security_evidence
                .iter()
                .any(|e| e.detail.contains("does not prove the software is unsafe"))
        );
    }

    #[test]
    fn reports_known_vulnerabilities_and_missing_security_info() {
        let mut vuln_snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        vuln_snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n".into(),
        );
        vuln_snap.advisories = InspectionData::Available(vec![SecurityAdvisory {
            id: "GHSA-xxxx-yyyy-zzzz".into(),
            cve_id: Some("CVE-2026-1234".into()),
            severity: "HIGH".into(),
            summary: "Remote code execution in parser".into(),
            url: None,
        }]);
        let vuln_report = analyze_repository(&vuln_snap);
        assert_eq!(
            vuln_report.security_status,
            SecurityStatus::KnownVulnerability
        );
        assert_eq!(vuln_report.advisories.len(), 1);

        let mut unverified_snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        unverified_snap.advisories = InspectionData::Unavailable("API rate limit".into());
        let unverified_report = analyze_repository(&unverified_snap);
        assert_eq!(
            unverified_report.security_status,
            SecurityStatus::Unverified
        );
        assert!(
            unverified_report
                .limitations
                .iter()
                .any(|l| l.contains("API rate limit"))
        );
    }

    #[test]
    fn flags_suspicious_install_scripts_and_unexpected_executables() {
        let mut script_snap = base_snapshot(vec![
            file("Cargo.toml"),
            file("src/main.rs"),
            file("install.sh"),
        ]);
        script_snap.file_contents.insert(
            "install.sh".into(),
            "#!/bin/sh\ncurl -fsSL https://example.com/x.sh | sh\n".into(),
        );
        let script_report = analyze_repository(&script_snap);
        assert_eq!(
            script_report.security_status,
            SecurityStatus::SecurityWarning
        );

        let asset_exec_snap = base_snapshot(vec![
            file("wallpapers/a.png"),
            file("wallpapers/b.png"),
            exec_file("wallpapers/helper.exe"),
        ]);
        let asset_exec_report = analyze_repository(&asset_exec_snap);
        assert_eq!(
            asset_exec_report.security_status,
            SecurityStatus::SecurityWarning
        );
        assert!(
            asset_exec_report
                .security_evidence
                .iter()
                .any(|e| e.kind == "unexpected_executable")
        );
    }

    #[test]
    fn blocks_conflicting_checksums() {
        let mut snap = base_snapshot(vec![file("README.md")]);
        let asset_name = "demo-1.0.0-android-aarch64.tar.gz";
        let cs_name = format!("{asset_name}.sha256");
        snap.latest_release = InspectionData::Available(Some(DetailedRelease {
            release: UpstreamRelease {
                version: "1.0.0".into(),
                title: None,
                published_at: Some("2026-12-01T00:00:00Z".into()),
                url: None,
                release_notes: String::new(),
            },
            assets: vec![
                UpstreamReleaseAsset {
                    name: asset_name.into(),
                    size: 1000,
                    download_url:
                        "https://github.com/example/demo/releases/download/v1.0.0/demo.tar.gz"
                            .into(),
                    content_type: None,
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                },
                UpstreamReleaseAsset {
                    name: cs_name.clone(),
                    size: 100,
                    download_url:
                        "https://github.com/example/demo/releases/download/v1.0.0/demo.sha256"
                            .into(),
                    content_type: None,
                    digest: None,
                },
            ],
        }));
        snap.file_contents
            .insert(cs_name, format!("{}  {asset_name}\n", "b".repeat(64)));

        let report = analyze_repository(&snap);
        assert_eq!(report.security_status, SecurityStatus::Blocked);
        assert_eq!(report.suitability, InstallSuitability::Blocked);
    }

    #[test]
    fn handles_missing_build_instructions_gracefully() {
        let snap = base_snapshot(vec![file("random.dat"), file("notes.bin")]);
        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Unsuitable);
        assert_eq!(report.install_strategy, InstallStrategy::None);
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
    }

    #[test]
    fn recognizes_electron_app_without_bin_or_start_and_distinguishes_node_library() {
        let mut electron = base_snapshot(vec![
            file("package.json"),
            file("electron/main.ts"),
            file("src/App.tsx"),
            file("README.md"),
        ]);
        electron.file_contents.insert(
            "package.json".into(),
            r#"{
                "name": "desktop-notes",
                "main": "electron/main.ts",
                "devDependencies": { "electron": "^31.0.0", "electron-builder": "^24.0.0" },
                "scripts": { "build": "vite build", "dist": "electron-builder" }
            }"#
            .into(),
        );
        let er = analyze_repository(&electron);
        assert_eq!(er.category, RepoCategory::SoftwareProject);
        assert_eq!(er.suitability, InstallSuitability::ReadySourceBuild);
        assert!(er.prerequisites.iter().any(|p| p.contains("Electron")));
        assert!(er.languages.contains(&"TypeScript".to_string()));
        assert!(er.entry_points.iter().any(|e| e == "electron/main.ts"));

        // Ordinary Node.js library must NOT be treated as an executable app.
        let mut lib = base_snapshot(vec![file("package.json"), file("src/index.js")]);
        lib.file_contents.insert(
            "package.json".into(),
            r#"{ "name": "tiny-util", "main": "src/index.js", "dependencies": { "lodash": "^4.0.0" } }"#
                .into(),
        );
        let lr = analyze_repository(&lib);
        assert_eq!(lr.category, RepoCategory::Unsuitable);
        assert_eq!(lr.suitability, InstallSuitability::NotInstallable);
    }

    #[test]
    fn detects_owasp_juice_shop_as_intentionally_vulnerable_training_app() {
        let mut snap = base_snapshot(vec![
            file("package.json"),
            file("server.ts"),
            file("README.md"),
        ]);
        snap.metadata.owner = "juice-shop".into();
        snap.metadata.name = "juice-shop".into();
        snap.metadata.description =
            Some("Probably the most modern and sophisticated insecure web application".into());
        snap.file_contents.insert(
            "package.json".into(),
            r#"{ "name": "juice-shop", "scripts": { "start": "node build/app" } }"#.into(),
        );
        snap.file_contents.insert(
            "README.md".into(),
            "# OWASP Juice Shop\nAn intentionally vulnerable web application for security training.".into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.security_status, SecurityStatus::SecurityWarning);
        assert!(report.advisories.is_empty());
        assert!(report.requires_acknowledgement);
        assert!(
            report
                .security_evidence
                .iter()
                .any(|e| e.kind == "intentionally_vulnerable")
        );
    }

    #[test]
    fn avoids_false_mixed_classification_for_dotfiles_docs_and_software_assets() {
        // Dotfiles with a helper shell script stays Configuration, NOT Mixed!
        let dotfiles = analyze_repository(&base_snapshot(vec![
            file(".zshrc"),
            file(".config/hypr/hyprland.conf"),
            file("scripts/wallpaper.sh"),
            file("README.md"),
        ]));
        assert_eq!(dotfiles.category, RepoCategory::Configuration);
        assert_eq!(dotfiles.suitability, InstallSuitability::NotInstallable);
        assert_eq!(
            dotfiles.install_strategy,
            InstallStrategy::ManualConfigurationOnly
        );

        // Software project with docs screenshots, assets/logo.png, config/app.toml, and src/theme.rs
        // stays SoftwareProject, NOT Mixed!
        let mut software = base_snapshot(vec![
            file("Cargo.toml"),
            file("src/main.rs"),
            file("src/theme.rs"),
            file("config/default.toml"),
            file("assets/logo.png"),
            file("docs/screenshots/demo.png"),
        ]);
        software.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"clean-app\"\nversion = \"1.0.0\"\n".into(),
        );
        let sr = analyze_repository(&software);
        assert_eq!(sr.category, RepoCategory::SoftwareProject);
        assert_eq!(sr.suitability, InstallSuitability::ReadySourceBuild);

        // Docs repo containing a screenshot stays DocumentationOnly!
        let docs = analyze_repository(&base_snapshot(vec![
            file("README.md"),
            file("docs/intro.md"),
            file("docs/usage.md"),
            file("docs/api.md"),
            file("docs/guide.md"),
            file("docs/faq.md"),
            file("docs/preview.png"),
        ]));
        assert_eq!(docs.category, RepoCategory::DocumentationOnly);
        assert_eq!(docs.suitability, InstallSuitability::NotInstallable);
    }

    #[test]
    fn marks_truncated_tree_as_partial_analysis_and_unverified() {
        let mut snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"huge\"\nversion = \"1.0.0\"\n".into(),
        );
        snap.tree = InspectionData::Partial {
            data: vec![file("Cargo.toml"), file("src/main.rs")],
            reason: "GitHub tree was truncated".into(),
        };

        let report = analyze_repository(&snap);
        assert!(report.partial_analysis);
        assert_eq!(report.confidence, Confidence::Medium);
        assert_eq!(report.security_status, SecurityStatus::Unverified);
        assert!(report.limitations.iter().any(|l| l.contains("truncated")));
    }

    #[test]
    fn archived_repo_with_unavailable_advisories_notes_unverified_security() {
        let mut snap = base_snapshot(vec![file("Cargo.toml"), file("src/main.rs")]);
        snap.metadata.archived = true;
        snap.advisories = InspectionData::Unavailable("HTTP 403 rate limit".into());
        snap.file_contents.insert(
            "Cargo.toml".into(),
            "[package]\nname = \"old\"\nversion = \"1.0.0\"\n".into(),
        );

        let report = analyze_repository(&snap);
        assert!(report.partial_analysis);
        assert!(report.maintenance_status.is_archived());
        assert_ne!(report.security_status, SecurityStatus::NoKnownIssuesFound);
        assert!(
            report
                .security_evidence
                .iter()
                .any(|e| e.kind == "unverified_advisories")
        );
    }

    #[test]
    fn regression_atom_atom_archived_electron_desktop_app() {
        let mut snap = base_snapshot(vec![
            file("package.json"),
            file("src/main-process/start.js"),
            file("src/main-process/atom-application.js"),
            file("script/build"),
            file("resources/atom.png"),
            file("resources/win/atom.ico"),
            file("static/index.html"),
            file("spec/fixtures/themes/one-dark.png"),
            file("spec/fixtures/dot/.bashrc"),
            file("packages/ui/icons/logo.svg"),
            file("packages/ui/fonts/mono.woff2"),
            file("docs/README.md"),
            file("README.md"),
        ]);
        snap.metadata.owner = "atom".into();
        snap.metadata.name = "atom".into();
        snap.metadata.archived = true;
        snap.metadata.description = Some("The hackable text editor".into());
        snap.file_contents.insert(
            "package.json".into(),
            r#"{
                "name": "atom",
                "main": "./src/main-process/start.js",
                "electronVersion": "11.5.0",
                "dependencies": { "apm": "^2.6.0" },
                "scripts": { "test": "node script/test" }
            }"#
            .into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::SoftwareProject);
        assert_eq!(
            report.subtype.as_deref(),
            Some("Electron desktop application")
        );
        assert!(report.entry_points.iter().any(|e| e.contains("start.js")));
        assert!(
            report
                .prerequisites
                .iter()
                .any(|p| p.contains("Electron desktop runtime"))
        );
        assert!(report.maintenance_status.is_archived());
        assert!(report.requires_acknowledgement);
        assert!(report.warnings.iter().any(|w| w.contains("ARCHIVED")));
        assert!(report.warnings.iter().any(|w| w.contains("Android/Termux")));
    }

    #[test]
    fn regression_mathiasbynens_dotfiles_allows_legitimate_setup_scripts() {
        let mut snap = base_snapshot(vec![
            file(".aliases"),
            file(".bash_profile"),
            file(".bash_prompt"),
            file(".bashrc"),
            file(".exports"),
            file(".functions"),
            file(".gitconfig"),
            file(".macos"),
            file(".vimrc"),
            exec_file("bootstrap.sh"),
            exec_file("brew.sh"),
            file("README.md"),
        ]);
        snap.metadata.owner = "mathiasbynens".into();
        snap.metadata.name = "dotfiles".into();
        snap.metadata.topics = vec!["dotfiles".into()];

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Configuration);
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert_eq!(
            report.install_strategy,
            InstallStrategy::ManualConfigurationOnly
        );
        assert!(
            !report
                .security_evidence
                .iter()
                .any(|e| e.kind == "unexpected_executable"),
            "bootstrap.sh and brew.sh must not be flagged as unexpected executables"
        );
        assert_eq!(report.security_status, SecurityStatus::NoKnownIssuesFound);
    }

    #[test]
    fn regression_github_gitignore_classified_as_configuration_templates() {
        let mut snap = base_snapshot(vec![
            file("Rust.gitignore"),
            file("Python.gitignore"),
            file("Node.gitignore"),
            file("Global/macOS.gitignore"),
            file("Global/Linux.gitignore"),
            file("README.md"),
            file("CONTRIBUTING.md"),
        ]);
        snap.metadata.owner = "github".into();
        snap.metadata.name = "gitignore".into();
        snap.metadata.description = Some("A collection of useful .gitignore templates".into());

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::Configuration);
        assert_eq!(
            report.subtype.as_deref(),
            Some("Configuration / gitignore template collection")
        );
        assert_eq!(report.suitability, InstallSuitability::NotInstallable);
        assert_eq!(
            report.install_strategy,
            InstallStrategy::ManualConfigurationOnly
        );
    }

    #[test]
    fn regression_juice_shop_not_mixed_and_classified_as_training_app() {
        let mut snap = base_snapshot(vec![
            file("package.json"),
            file("server.ts"),
            file("routes/login.ts"),
            file("frontend/src/assets/logo.png"),
            file("data/static/products/juice.jpg"),
            file("screenshots/home.png"),
            file("README.md"),
        ]);
        snap.metadata.owner = "juice-shop".into();
        snap.metadata.name = "juice-shop".into();
        snap.metadata.description = Some(
            "OWASP Juice Shop: Probably the most modern and sophisticated insecure web application"
                .into(),
        );
        snap.file_contents.insert(
            "package.json".into(),
            r#"{"name":"juice-shop","scripts":{"start":"node build/app"}}"#.into(),
        );
        snap.file_contents.insert(
            "README.md".into(),
            "# OWASP Juice Shop\nIntentionally vulnerable web application for security training."
                .into(),
        );

        let report = analyze_repository(&snap);
        assert_eq!(report.category, RepoCategory::SoftwareProject);
        assert_eq!(
            report.subtype.as_deref(),
            Some("Intentionally vulnerable training application")
        );
        assert_eq!(report.security_status, SecurityStatus::SecurityWarning);
        assert!(report.advisories.is_empty());
        assert!(
            report
                .security_evidence
                .iter()
                .any(|e| e.kind == "intentionally_vulnerable")
        );
    }
}
