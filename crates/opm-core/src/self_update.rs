use crate::audit::{
    AuditStatus, DetailedRelease, ReleaseChanges, UpstreamRelease, UpstreamReleaseAsset,
    parse_release_notes, parse_semver,
};
use crate::changelog::PackageChangelog;
use crate::error::ErrorCode;
use crate::receipts::sha256_file;
use crate::{host_architecture, host_os};
use flate2::read::GzDecoder;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use tar::{Archive, EntryType};

pub const DEFAULT_OPM_OWNER: &str = "Reingl";
pub const DEFAULT_OPM_REPOSITORY: &str = "OPM";
pub const MAX_METADATA_ASSET_BYTES: usize = 1024 * 1024;
const MAX_EXTRACTED_BINARY_BYTES: u64 = 128 * 1024 * 1024;

/// Provider-agnostic upstream source for checking OPM self-updates.
pub trait UpdateSource {
    fn fetch_latest_release(&self) -> Result<Option<DetailedRelease>, String>;
    fn fetch_text_asset(&self, url: &str, max_bytes: usize) -> Result<String, String>;
}

/// Structured state of release changelog metadata.
#[derive(Debug, Clone)]
pub enum ChangelogStatus {
    /// Validated `opm-changelog.toml` matched to the target release.
    Structured(PackageChangelog),
    /// Parsed release notes from the release body (when no TOML asset is present).
    ReleaseNotes(ReleaseChanges),
    /// No changelog or release notes were provided.
    Missing,
    /// A changelog asset was found, but could not be parsed or trusted.
    Invalid { reason: String, source: String },
}

/// Result of checking upstream for an OPM self-update before downloading any binary.
#[derive(Debug, Clone)]
pub struct UpdatePlan {
    pub status: AuditStatus,
    pub installed_version: String,
    pub available_version: Option<String>,
    pub release_title: Option<String>,
    pub release_date: Option<String>,
    pub release_url: Option<String>,
    pub target_os: String,
    pub target_arch: String,
    pub compatible: bool,
    pub incompatibility_reason: Option<String>,
    pub available_platforms: Vec<String>,
    pub asset: Option<UpstreamReleaseAsset>,
    pub checksum_asset: Option<UpstreamReleaseAsset>,
    pub checksum_available: bool,
    pub checksum_source: Option<String>,
    pub checksum_sha256: Option<String>,
    pub changelog: ChangelogStatus,
    pub error: Option<String>,
}

/// Summary of a completed safe executable replacement.
#[derive(Debug, Clone)]
pub struct ReplacementReport {
    pub installed_path: PathBuf,
    pub previous_sha256: String,
    pub new_sha256: String,
    pub backup_cleaned: bool,
}

/// Guard that cleans up a temporary staging directory when dropped.
pub struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    pub fn create(prefix: &str) -> Result<Self, String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path)
            .map_err(|error| format!("Cannot create staging directory: {error}"))?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Human-friendly platform label (e.g. `Android ARM64`).
pub fn platform_display_name(os: &str, arch: &str) -> String {
    let os_label = match os {
        "android" => "Android",
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    };

    let arch_label = match arch {
        "aarch64" => "ARM64",
        "x86_64" => "x86_64",
        "arm" => "ARM",
        "x86" => "x86",
        other => other,
    };

    format!("{os_label} {arch_label}")
}

/// Format a byte count into a readable string (e.g. `4.28 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Format an ISO-8601 timestamp or date string into a clean `YYYY-MM-DD` date when possible.
pub fn format_release_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 10
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && trimmed[..4].chars().all(|c| c.is_ascii_digit())
    {
        return trimmed[..10].to_string();
    }
    trimmed.to_string()
}

/// Check an upstream source for a newer OPM release for the host platform.
pub fn check_for_update(source: &dyn UpdateSource, installed_version: &str) -> UpdatePlan {
    check_for_update_for_platform(source, installed_version, host_os(), host_architecture())
}

/// Check an upstream source for a newer OPM release targeting a specific OS and architecture.
pub fn check_for_update_for_platform(
    source: &dyn UpdateSource,
    installed_version: &str,
    target_os: &str,
    target_arch: &str,
) -> UpdatePlan {
    let installed = match parse_semver(installed_version) {
        Ok(version) => version,
        Err(error) => {
            return failed_plan(
                installed_version,
                target_os,
                target_arch,
                format!("Invalid installed OPM version '{installed_version}': {error}"),
            );
        }
    };

    let detailed = match source.fetch_latest_release() {
        Ok(Some(detailed)) => detailed,
        Ok(None) => {
            return failed_plan(
                installed_version,
                target_os,
                target_arch,
                "No published OPM release was found upstream.".into(),
            );
        }
        Err(error) => {
            return failed_plan(installed_version, target_os, target_arch, error);
        }
    };

    let latest = match parse_semver(&detailed.release.version) {
        Ok(version) => version,
        Err(error) => {
            return failed_plan(
                installed_version,
                target_os,
                target_arch,
                format!(
                    "Invalid upstream release version '{}': {error}",
                    detailed.release.version
                ),
            );
        }
    };

    let status = match latest.cmp(&installed) {
        std::cmp::Ordering::Greater => AuditStatus::UpdateAvailable,
        std::cmp::Ordering::Equal => AuditStatus::UpToDate,
        std::cmp::Ordering::Less => AuditStatus::InstalledVersionNewer,
    };

    let changelog = resolve_changelog(source, &detailed.release, &detailed.assets);

    let (asset, available_platforms, asset_error) = if is_supported_platform(target_os, target_arch)
    {
        match select_compatible_asset(&detailed.assets, target_os, target_arch) {
            Ok((selected, discovered)) => (selected, discovered, None),
            Err(err) => (None, Vec::new(), Some(err)),
        }
    } else {
        (
            None,
            Vec::new(),
            Some(format!(
                "Unsupported platform for OPM self-update: {}. Supported platforms: Android ARM64, Android x86_64, Linux ARM64, Linux x86_64.",
                platform_display_name(target_os, target_arch)
            )),
        )
    };

    let compatible = asset.is_some();
    let incompatibility_reason = if compatible {
        None
    } else if let Some(err) = asset_error {
        Some(err)
    } else if available_platforms.is_empty() {
        Some(format!(
            "No downloadable OPM binary asset was found for {}.",
            platform_display_name(target_os, target_arch)
        ))
    } else {
        Some(format!(
            "No compatible build for {}. Available: {}",
            platform_display_name(target_os, target_arch),
            available_platforms.join(", ")
        ))
    };

    let (checksum_asset, checksum_error) = match asset.as_ref() {
        Some(selected) => match find_checksum_asset(&detailed.assets, &selected.name) {
            Ok(cs) => (cs, None),
            Err(err) => (None, Some(err)),
        },
        None => (None, None),
    };

    let provider_digest = asset
        .as_ref()
        .and_then(|selected| selected.digest.as_deref())
        .and_then(|digest| parse_provider_digest(digest).ok());
    let has_provider_digest = provider_digest.is_some();

    let (checksum_available, checksum_source) = if checksum_error.is_some() {
        (false, None)
    } else {
        match (&checksum_asset, has_provider_digest) {
            (Some(cs), true) => (true, Some(format!("{} + release digest", cs.name))),
            (Some(cs), false) => (true, Some(cs.name.clone())),
            (None, true) => (true, Some("release digest".into())),
            (None, false) => (false, None),
        }
    };

    let (checksum_sha256, checksum_error) = if let Some(err) = checksum_error {
        (None, Some(err))
    } else if let (Some(selected), Some(cs)) = (asset.as_ref(), checksum_asset.as_ref()) {
        match source
            .fetch_text_asset(&cs.download_url, MAX_METADATA_ASSET_BYTES)
            .and_then(|content| parse_checksum_file(&content, &selected.name))
        {
            Ok(from_file) => {
                if let Some(ref from_digest) = provider_digest {
                    if &from_file != from_digest {
                        (
                            None,
                            Some(format!(
                                "Checksum mismatch between checksum asset ({from_file}) and provider digest ({from_digest})."
                            )),
                        )
                    } else {
                        (Some(from_file), None)
                    }
                } else {
                    (Some(from_file), None)
                }
            }
            // If fetching the checksum asset fails during preview, keep provider digest if present.
            Err(_) => (provider_digest, None),
        }
    } else {
        (provider_digest, None)
    };

    let checksum_available = checksum_available && checksum_error.is_none();

    UpdatePlan {
        status,
        installed_version: crate::audit::normalize_version_str(installed_version).to_string(),
        available_version: Some(
            crate::audit::normalize_version_str(&detailed.release.version).to_string(),
        ),
        release_title: detailed.release.title,
        release_date: detailed
            .release
            .published_at
            .as_deref()
            .map(format_release_date),
        release_url: detailed.release.url,
        target_os: target_os.to_string(),
        target_arch: target_arch.to_string(),
        compatible,
        incompatibility_reason,
        available_platforms,
        asset,
        checksum_asset,
        checksum_available,
        checksum_source,
        checksum_sha256,
        changelog,
        error: checksum_error,
    }
}

fn failed_plan(
    installed_version: &str,
    target_os: &str,
    target_arch: &str,
    error: String,
) -> UpdatePlan {
    UpdatePlan {
        status: AuditStatus::CheckFailed,
        installed_version: installed_version.to_string(),
        available_version: None,
        release_title: None,
        release_date: None,
        release_url: None,
        target_os: target_os.to_string(),
        target_arch: target_arch.to_string(),
        compatible: false,
        incompatibility_reason: None,
        available_platforms: Vec::new(),
        asset: None,
        checksum_asset: None,
        checksum_available: false,
        checksum_source: None,
        checksum_sha256: None,
        changelog: ChangelogStatus::Missing,
        error: Some(error),
    }
}

/// Resolve release changelog preferring `opm-changelog.toml`, never fabricating entries.
pub fn resolve_changelog(
    source: &dyn UpdateSource,
    release: &UpstreamRelease,
    assets: &[UpstreamReleaseAsset],
) -> ChangelogStatus {
    if let Some(asset) = assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case("opm-changelog.toml"))
    {
        let content = match source.fetch_text_asset(&asset.download_url, MAX_METADATA_ASSET_BYTES) {
            Ok(content) => content,
            Err(error) => {
                return ChangelogStatus::Invalid {
                    reason: format!("Could not retrieve {}: {error}", asset.name),
                    source: asset.name.clone(),
                };
            }
        };

        let changelog = match PackageChangelog::from_toml(&content) {
            Ok(changelog) => changelog,
            Err(error) => {
                return ChangelogStatus::Invalid {
                    reason: format!("Malformed or invalid {}: {error}", asset.name),
                    source: asset.name.clone(),
                };
            }
        };

        if changelog.package != "opm" {
            return ChangelogStatus::Invalid {
                reason: format!(
                    "Changelog package '{}' does not match 'opm'",
                    changelog.package
                ),
                source: asset.name.clone(),
            };
        }

        let changelog_ver = parse_semver(&changelog.version);
        let release_ver = parse_semver(&release.version);

        match (changelog_ver, release_ver) {
            (Ok(cv), Ok(rv)) if cv == rv => return ChangelogStatus::Structured(changelog),
            _ => {
                return ChangelogStatus::Invalid {
                    reason: format!(
                        "Changelog version '{}' does not match release version '{}'",
                        changelog.version, release.version
                    ),
                    source: asset.name.clone(),
                };
            }
        }
    }

    let trimmed_notes = release.release_notes.trim();
    if trimmed_notes.is_empty() {
        return ChangelogStatus::Missing;
    }

    let parsed = parse_release_notes(trimmed_notes);
    let has_any = !parsed.features.is_empty()
        || !parsed.fixes.is_empty()
        || !parsed.improvements.is_empty()
        || !parsed.breaking_changes.is_empty()
        || !parsed.security.is_empty()
        || !parsed.deprecated.is_empty()
        || !parsed.removed.is_empty()
        || !parsed.other.is_empty();

    if has_any {
        ChangelogStatus::ReleaseNotes(parsed)
    } else {
        ChangelogStatus::Missing
    }
}

fn is_metadata_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".sha256")
        || lower.ends_with(".sha512")
        || lower.ends_with(".sig")
        || lower.ends_with(".asc")
        || lower.ends_with(".toml")
        || lower.ends_with(".json")
        || lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower == "sha256sums"
        || lower == "checksums"
}

fn detect_asset_platform(name: &str) -> (Option<&'static str>, Option<&'static str>) {
    let lower = name.to_ascii_lowercase();
    let base = lower
        .strip_suffix(".tar.gz")
        .or_else(|| lower.strip_suffix(".tgz"))
        .or_else(|| lower.strip_suffix(".zip"))
        .or_else(|| lower.strip_suffix(".exe"))
        .unwrap_or(&lower);

    // Normalize common hyphen/underscore arch tokens before splitting on delimiters.
    let normalized = base.replace("x86_64", "x8664").replace("x86-64", "x8664");

    let tokens: Vec<&str> = normalized
        .split(['-', '_', '.'])
        .filter(|t| !t.is_empty())
        .collect();

    let os = if tokens.contains(&"android") {
        Some("android")
    } else if tokens.contains(&"linux") {
        Some("linux")
    } else if tokens.contains(&"macos") || tokens.contains(&"darwin") {
        Some("macos")
    } else if tokens.contains(&"windows") || tokens.contains(&"win64") || tokens.contains(&"win32")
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

/// Returns whether `(os, arch)` is a supported self-update target platform.
pub fn is_supported_platform(os: &str, arch: &str) -> bool {
    matches!((os, arch), ("android" | "linux", "aarch64" | "x86_64"))
}

/// Select the unique compatible OPM binary/archive asset for `(target_os, target_arch)`.
///
/// Strictly requires matching OS (e.g., never mixes `linux` and `android`), and rejects
/// releases where more than one candidate matches the target platform.
pub fn select_compatible_asset(
    assets: &[UpstreamReleaseAsset],
    target_os: &str,
    target_arch: &str,
) -> Result<(Option<UpstreamReleaseAsset>, Vec<String>), String> {
    let mut matches = Vec::new();
    let mut discovered = Vec::new();

    for asset in assets {
        if is_metadata_asset(&asset.name) {
            continue;
        }

        let lower = asset.name.to_ascii_lowercase();
        if !(lower == "opm" || lower.starts_with("opm-") || lower.starts_with("opm_")) {
            continue;
        }

        let (os, arch) = detect_asset_platform(&asset.name);

        if let (Some(detected_os), Some(detected_arch)) = (os, arch) {
            let label = platform_display_name(detected_os, detected_arch);
            if !discovered.contains(&label) {
                discovered.push(label);
            }

            if detected_os == target_os && detected_arch == target_arch {
                matches.push(asset.clone());
            }
        }
    }

    if matches.len() > 1 {
        let names: Vec<&str> = matches.iter().map(|asset| asset.name.as_str()).collect();
        return Err(format!(
            "Ambiguous release assets for {}: found multiple matching candidates ({}). Refusing to guess.",
            platform_display_name(target_os, target_arch),
            names.join(", ")
        ));
    }

    matches.sort_by_key(|asset| {
        let lower = asset.name.to_ascii_lowercase();
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            0
        } else if lower.ends_with(".zip") {
            2
        } else {
            1
        }
    });

    Ok((matches.into_iter().next(), discovered))
}

/// Find the unique checksum asset matching a given release asset name.
///
/// Prefers exact `<asset-name>.sha256` matches, falling back to generic checksum files
/// (`SHA256SUMS`, `SHA256SUMS.txt`, `checksums.txt`). Rejects ambiguity at either level.
pub fn find_checksum_asset(
    assets: &[UpstreamReleaseAsset],
    asset_name: &str,
) -> Result<Option<UpstreamReleaseAsset>, String> {
    let exact = format!("{asset_name}.sha256");
    let exact_matches: Vec<&UpstreamReleaseAsset> = assets
        .iter()
        .filter(|asset| asset.name.eq_ignore_ascii_case(&exact))
        .collect();

    if exact_matches.len() > 1 {
        let names: Vec<&str> = exact_matches.iter().map(|a| a.name.as_str()).collect();
        return Err(format!(
            "Ambiguous checksum assets for '{asset_name}': found multiple exact matches ({}). Refusing to guess.",
            names.join(", ")
        ));
    }

    if let Some(asset) = exact_matches.into_iter().next() {
        return Ok(Some(asset.clone()));
    }

    let fallbacks = ["sha256sums", "sha256sums.txt", "checksums.txt"];
    let generic_matches: Vec<&UpstreamReleaseAsset> = assets
        .iter()
        .filter(|asset| fallbacks.contains(&asset.name.to_ascii_lowercase().as_str()))
        .collect();

    if generic_matches.len() > 1 {
        let names: Vec<&str> = generic_matches.iter().map(|a| a.name.as_str()).collect();
        return Err(format!(
            "Ambiguous checksum assets for '{asset_name}': found multiple generic checksum files ({}). Refusing to guess.",
            names.join(", ")
        ));
    }

    Ok(generic_matches.into_iter().next().cloned())
}

fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse a provider digest string in the form `sha256:<64 hex chars>`.
pub fn parse_provider_digest(digest: &str) -> Result<String, String> {
    let hex = digest
        .trim()
        .strip_prefix("sha256:")
        .ok_or_else(|| "Unsupported provider digest algorithm (expected sha256)".to_string())?
        .trim();

    if !is_valid_sha256(hex) {
        return Err("Invalid SHA-256 digest format from provider".into());
    }

    Ok(hex.to_ascii_lowercase())
}

/// Parse a `.sha256` or `SHA256SUMS` file and extract the expected digest for `expected_filename`.
pub fn parse_checksum_file(content: &str, expected_filename: &str) -> Result<String, String> {
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();

    if lines.is_empty() {
        return Err("Checksum file is empty.".into());
    }

    // Single bare hash (no filename).
    if lines.len() == 1 && is_valid_sha256(lines[0]) {
        return Ok(lines[0].to_ascii_lowercase());
    }

    let mut matched: Option<String> = None;

    for line in &lines {
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash = parts.next().unwrap_or_default().trim();
        let rest = parts.next().unwrap_or_default().trim();

        let filename = rest
            .strip_prefix('*')
            .unwrap_or(rest)
            .rsplit('/')
            .next()
            .unwrap_or(rest);

        if filename == expected_filename {
            if !is_valid_sha256(hash) {
                return Err(format!(
                    "Invalid SHA-256 checksum for '{expected_filename}'."
                ));
            }
            let normalized = hash.to_ascii_lowercase();
            if let Some(ref existing) = matched {
                if existing != &normalized {
                    return Err(format!(
                        "Conflicting SHA-256 checksum entries for '{expected_filename}'."
                    ));
                }
            } else {
                matched = Some(normalized);
            }
        }
    }

    matched.ok_or_else(|| {
        format!("Checksum file does not contain an entry for '{expected_filename}'.")
    })
}

/// Resolve and cross-check the expected SHA-256 digest for the selected asset.
///
/// Refuses to return Ok when no trusted checksum is available or when two sources disagree.
pub fn resolve_expected_sha256(
    source: &dyn UpdateSource,
    asset: &UpstreamReleaseAsset,
    checksum_asset: Option<&UpstreamReleaseAsset>,
) -> Result<String, String> {
    let file_hash = if let Some(cs_asset) = checksum_asset {
        let content = source.fetch_text_asset(&cs_asset.download_url, MAX_METADATA_ASSET_BYTES)?;
        Some(parse_checksum_file(&content, &asset.name)?)
    } else {
        None
    };

    let digest_hash = asset
        .digest
        .as_deref()
        .map(parse_provider_digest)
        .transpose()?;

    match (file_hash, digest_hash) {
        (Some(from_file), Some(from_digest)) => {
            if from_file != from_digest {
                return Err(format!(
                    "Checksum mismatch between checksum asset ({from_file}) and provider digest ({from_digest})."
                ));
            }
            Ok(from_file)
        }
        (Some(from_file), None) => Ok(from_file),
        (None, Some(from_digest)) => Ok(from_digest),
        (None, None) => Err(
            "Release does not provide a SHA-256 checksum for this asset. Refusing to install an unverified binary."
                .into(),
        ),
    }
}

/// Safely extract the OPM executable from a verified `.tar.gz` archive.
pub fn extract_binary_from_tar_gz(
    archive_path: &Path,
    destination_dir: &Path,
    target_os: &str,
) -> Result<PathBuf, String> {
    if !matches!(target_os, "android" | "linux") {
        return Err(format!(
            "Unsupported target operating system for self-update extraction: {target_os}"
        ));
    }

    let expected_name = "opm";

    let file = File::open(archive_path).map_err(|error| format!("Cannot open archive: {error}"))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    let mut extracted: Option<PathBuf> = None;

    for entry in archive
        .entries()
        .map_err(|error| format!("Invalid tar archive: {error}"))?
    {
        let mut entry = entry.map_err(|error| format!("Corrupt archive entry: {error}"))?;
        let entry_path = entry
            .path()
            .map_err(|error| format!("Invalid archive entry path: {error}"))?
            .into_owned();

        if entry_path.is_absolute()
            || entry_path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(format!(
                "Unsafe path in update archive: {}",
                entry_path.display()
            ));
        }

        let entry_type = entry.header().entry_type();
        match entry_type {
            EntryType::Regular => {}
            EntryType::Directory => continue,
            EntryType::Symlink | EntryType::Link => {
                return Err(format!(
                    "Refusing to extract link from update archive: {}",
                    entry_path.display()
                ));
            }
            EntryType::Char | EntryType::Block => {
                return Err(format!(
                    "Refusing to extract device entry from update archive: {}",
                    entry_path.display()
                ));
            }
            EntryType::Fifo => {
                return Err(format!(
                    "Refusing to extract FIFO entry from update archive: {}",
                    entry_path.display()
                ));
            }
            other => {
                return Err(format!(
                    "Refusing to extract unsupported archive entry type ({other:?}): {}",
                    entry_path.display()
                ));
            }
        }

        let is_target = entry_path == Path::new(expected_name)
            || entry_path == Path::new("bin").join(expected_name);

        if !is_target {
            continue;
        }

        if extracted.is_some() {
            return Err(format!(
                "Update archive contains multiple '{expected_name}' executables."
            ));
        }

        let size = entry
            .header()
            .size()
            .map_err(|error| format!("Cannot read archive entry size: {error}"))?;

        if size == 0 || size > MAX_EXTRACTED_BINARY_BYTES {
            return Err(format!(
                "Extracted executable size ({size} bytes) is out of safe bounds."
            ));
        }

        let out_path = destination_dir.join(expected_name);
        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)
            .map_err(|error| format!("Cannot create extracted executable: {error}"))?;

        let extract_result = (|| -> Result<(), String> {
            let copied = std::io::copy(&mut entry, &mut out_file)
                .map_err(|error| format!("Failed extracting executable: {error}"))?;

            if copied != size {
                return Err(format!(
                    "Incomplete extracted executable: expected {size} bytes, got {copied}"
                ));
            }

            out_file
                .sync_all()
                .map_err(|error| format!("Cannot sync extracted executable: {error}"))?;

            drop(out_file);

            ensure_executable_permissions(&out_path)
        })();

        if let Err(err) = extract_result {
            let _ = fs::remove_file(&out_path);
            return Err(err);
        }

        extracted = Some(out_path);
    }

    extracted
        .ok_or_else(|| format!("Update archive did not contain the '{expected_name}' executable."))
}

/// Ensure the given file has executable permissions on Unix systems.
pub fn ensure_executable_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::Permissions::from_mode(0o755);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("Cannot set executable permissions: {error}"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Run `<binary> --version` and verify it succeeds and reports the expected version.
pub fn verify_executable_version(path: &Path, expected_version: &str) -> Result<String, String> {
    let output = Command::new(path)
        .arg("--version")
        .output()
        .map_err(|error| format!("Could not execute binary {}: {error}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Executable failed its --version check (exit {}){}",
            output.status,
            if stderr.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", stderr.trim())
            }
        ));
    }

    let version_text = String::from_utf8_lossy(&output.stdout).trim().to_string();

    let reported = version_text
        .strip_prefix("opm ")
        .ok_or_else(|| format!("Unexpected --version output: '{version_text}'"))?;

    let reported_ver = parse_semver(reported.trim())
        .map_err(|error| format!("Invalid version reported by binary '{reported}': {error}"))?;

    let expected_ver = parse_semver(expected_version)
        .map_err(|error| format!("Invalid expected version '{expected_version}': {error}"))?;

    if reported_ver != expected_ver {
        return Err(format!(
            "Version mismatch after update check: expected {expected_ver}, got {reported_ver}"
        ));
    }

    Ok(version_text)
}

/// Safely replace `installed` with `candidate`, preserving a backup until `verify` passes.
///
/// If replacement or post-replacement verification fails, the previous executable is restored.
pub fn replace_executable_safely<F>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    verify: F,
) -> Result<ReplacementReport, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    replace_executable_safely_inner(
        installed,
        candidate,
        expected_candidate_sha256,
        verify,
        &mut None,
        &mut |_| RecoveryDecision::Proceed,
        &mut |_| {},
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementFailure {
    pub message: String,
    pub code: ErrorCode,
    pub critical: bool,
    pub recovery: Option<String>,
    pub rollback_restored: bool,
    pub backup_path: Option<PathBuf>,
    pub manual_restore_command: Option<String>,
}

/// Decision returned by the recovery cancellation gate before restoration starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDecision {
    Proceed,
    Abort,
}

/// Verified context exposed to the recovery cancellation gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryContext {
    pub installed_path: PathBuf,
    pub backup_path: PathBuf,
    pub previous_sha256: String,
    pub candidate_sha256: String,
    pub verify_error: String,
}

/// Format a safe, copy-pasteable manual restoration command preserving shell safety.
pub fn manual_restore_command(backup: &Path, installed: &Path) -> String {
    let q = |p: &Path| {
        let s = p.display().to_string();
        format!("'{}'", s.replace('\'', "'\\''"))
    };
    format!(
        "cp -- {} {} && chmod 755 {}",
        q(backup),
        q(installed),
        q(installed)
    )
}

/// Lifecycle events emitted during automatic rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryEvent {
    Started,
    Succeeded,
    Failed,
}

pub fn replace_executable_safely_detailed<F>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    verify: F,
) -> Result<ReplacementReport, ReplacementFailure>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    replace_executable_safely_detailed_with_recovery(
        installed,
        candidate,
        expected_candidate_sha256,
        verify,
        |_| {},
    )
}

/// Detailed replacement with automatic rollback lifecycle notifications.
pub fn replace_executable_safely_detailed_with_recovery<F, C>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    verify: F,
    on_recovery: C,
) -> Result<ReplacementReport, ReplacementFailure>
where
    F: FnOnce(&Path) -> Result<(), String>,
    C: FnMut(RecoveryEvent),
{
    replace_executable_safely_with_cancellation(
        installed,
        candidate,
        expected_candidate_sha256,
        verify,
        |_| RecoveryDecision::Proceed,
        on_recovery,
    )
}

/// Detailed replacement with a pre-restoration cancellation gate.
///
/// If `on_cancel_gate` returns `RecoveryDecision::Abort`, OPM leaves the failed replacement
/// at `installed`, preserves the verified backup at `backup_path`, and returns
/// `ErrorCode::RecoveryAborted` (`OPM-R0003`) with exact manual restoration instructions.
pub fn replace_executable_safely_with_cancellation<F, G, C>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    verify: F,
    mut on_cancel_gate: G,
    mut on_recovery: C,
) -> Result<ReplacementReport, ReplacementFailure>
where
    F: FnOnce(&Path) -> Result<(), String>,
    G: FnMut(&RecoveryContext) -> RecoveryDecision,
    C: FnMut(RecoveryEvent),
{
    let mut failure = None;
    replace_executable_safely_inner(
        installed,
        candidate,
        expected_candidate_sha256,
        verify,
        &mut failure,
        &mut on_cancel_gate,
        &mut on_recovery,
    )
    .map_err(|message| {
        failure.unwrap_or(ReplacementFailure {
            message,
            code: ErrorCode::OperationFailed,
            critical: false,
            recovery: None,
            rollback_restored: false,
            backup_path: None,
            manual_restore_command: None,
        })
    })
}

fn replace_executable_safely_inner<F, G, C>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    verify: F,
    failure_state: &mut Option<ReplacementFailure>,
    on_cancel_gate: &mut G,
    on_recovery: &mut C,
) -> Result<ReplacementReport, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
    G: FnMut(&RecoveryContext) -> RecoveryDecision,
    C: FnMut(RecoveryEvent),
{
    if !installed.is_file() {
        return Err(format!(
            "Installed executable does not exist: {}",
            installed.display()
        ));
    }

    if !candidate.is_file() {
        return Err(format!(
            "Replacement candidate does not exist: {}",
            candidate.display()
        ));
    }

    if !is_valid_sha256(expected_candidate_sha256) {
        return Err("Invalid expected SHA-256 checksum for replacement candidate.".into());
    }

    let candidate_hash = sha256_file(candidate)?;
    if !candidate_hash.eq_ignore_ascii_case(expected_candidate_sha256) {
        return Err(format!(
            "Candidate SHA-256 mismatch. Expected {expected_candidate_sha256}, got {candidate_hash}"
        ));
    }

    let parent = installed
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Installed executable has no parent directory.".to_string())?;

    let pid = std::process::id();
    let temporary = parent.join(format!(".opm.{pid}.update"));
    let backup = parent.join(format!(".opm.{pid}.backup"));

    // Never silently delete or overwrite pre-existing recovery or staging files.
    match fs::symlink_metadata(&backup) {
        Ok(_) => {
            return Err(format!(
                "Existing recovery backup found at {}. Refusing to overwrite or delete it. Inspect or move it before retrying.",
                backup.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Cannot inspect recovery backup path {}: {error}",
                backup.display()
            ));
        }
    }

    match fs::symlink_metadata(&temporary) {
        Ok(_) => {
            return Err(format!(
                "Existing staging file found at {}. Refusing to overwrite or delete it. Inspect or move it before retrying.",
                temporary.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Cannot inspect staging file path {}: {error}",
                temporary.display()
            ));
        }
    }

    let previous_sha256 = sha256_file(installed)?;
    let original_permissions = fs::metadata(installed)
        .map_err(|error| format!("Cannot inspect installed executable permissions: {error}"))?
        .permissions();

    let mut created_temporary = false;
    let mut created_backup = false;

    // Stage candidate beside the installed executable without overwriting any existing file.
    let stage_result = (|| -> Result<(), String> {
        {
            let mut src = File::open(candidate)
                .map_err(|error| format!("Could not open replacement executable: {error}"))?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|error| {
                    format!(
                        "Could not create staging file {}: {error}",
                        temporary.display()
                    )
                })?;
            created_temporary = true;

            std::io::copy(&mut src, &mut dst)
                .map_err(|error| format!("Could not copy replacement executable: {error}"))?;

            fs::set_permissions(&temporary, original_permissions.clone())
                .map_err(|error| format!("Cannot preserve executable permissions: {error}"))?;

            dst.sync_all()
                .map_err(|error| format!("Cannot sync staged replacement: {error}"))?;
        }

        let staged_hash = sha256_file(&temporary)?;
        if !staged_hash.eq_ignore_ascii_case(expected_candidate_sha256) {
            return Err("Staged replacement checksum mismatch. Installation cancelled.".into());
        }

        // Keep a verified recoverable backup before replacing without overwriting any existing file.
        {
            let mut src = File::open(installed)
                .map_err(|error| format!("Could not open installed executable: {error}"))?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)
                .map_err(|error| {
                    format!(
                        "Could not create recovery backup {}: {error}",
                        backup.display()
                    )
                })?;
            created_backup = true;

            std::io::copy(&mut src, &mut dst)
                .map_err(|error| format!("Could not copy recoverable backup: {error}"))?;

            fs::set_permissions(&backup, original_permissions.clone())
                .map_err(|error| format!("Cannot preserve backup permissions: {error}"))?;

            dst.sync_all()
                .map_err(|error| format!("Cannot sync backup executable: {error}"))?;
        }

        let backup_hash = sha256_file(&backup)?;
        if backup_hash != previous_sha256 {
            return Err(
                "Backup checksum mismatch. Installation cancelled before modifying OPM.".into(),
            );
        }

        Ok(())
    })();

    if let Err(error) = stage_result {
        if created_temporary {
            let _ = fs::remove_file(&temporary);
        }
        if created_backup {
            let _ = fs::remove_file(&backup);
        }
        return Err(error);
    }

    // Atomically swap in the staged replacement.
    if let Err(error) = fs::rename(&temporary, installed) {
        if created_temporary {
            let _ = fs::remove_file(&temporary);
        }
        if created_backup {
            let _ = fs::remove_file(&backup);
        }
        return Err(format!(
            "Could not replace installed OPM executable: {error}. Original binary was not modified."
        ));
    }

    // Verify the replacement in place; offer cancellation gate then roll back automatically on failure.
    if let Err(verify_error) = verify(installed) {
        let context = RecoveryContext {
            installed_path: installed.to_path_buf(),
            backup_path: backup.clone(),
            previous_sha256: previous_sha256.clone(),
            candidate_sha256: candidate_hash.clone(),
            verify_error: verify_error.clone(),
        };

        if on_cancel_gate(&context) == RecoveryDecision::Abort {
            let restore_cmd = manual_restore_command(&backup, installed);
            let recovery = format!(
                "Verified backup preserved at: {}\nFailed replacement left at: {}\nManual restore command:\n  {restore_cmd}",
                backup.display(),
                installed.display()
            );
            let message = format!(
                "Automatic recovery aborted by user before restoration began (original verification error: {verify_error})."
            );
            *failure_state = Some(ReplacementFailure {
                message: message.clone(),
                code: ErrorCode::RecoveryAborted,
                critical: true,
                recovery: Some(recovery),
                rollback_restored: false,
                backup_path: Some(backup),
                manual_restore_command: Some(restore_cmd),
            });
            return Err(message);
        }

        on_recovery(RecoveryEvent::Started);

        let mut backup_still_at_path = true;
        let rollback_result = (|| -> Result<(), String> {
            fs::rename(&backup, installed).map_err(|error| format!("rename failed: {error}"))?;
            backup_still_at_path = false;

            let restored_hash = sha256_file(installed)?;
            if restored_hash != previous_sha256 {
                return Err("restored executable checksum mismatch".into());
            }

            Ok(())
        })();

        on_recovery(if rollback_result.is_ok() {
            RecoveryEvent::Succeeded
        } else {
            RecoveryEvent::Failed
        });

        match rollback_result {
            Ok(()) => {
                let message = format!(
                    "Replacement verification failed ({verify_error}). Previous OPM executable was restored cleanly."
                );
                *failure_state = Some(ReplacementFailure {
                    message: message.clone(),
                    code: ErrorCode::OperationFailed,
                    critical: false,
                    recovery: Some(
                        "The previous executable was restored and its SHA-256 checksum verified."
                            .to_string(),
                    ),
                    rollback_restored: true,
                    backup_path: None,
                    manual_restore_command: None,
                });
                return Err(message);
            }
            Err(rollback_error) => {
                let (recovery, saved_backup_path, restore_cmd) = if backup_still_at_path {
                    let cmd = manual_restore_command(&backup, installed);
                    (
                        format!(
                            "The recovery backup remains at {}. Preserve it for manual restoration.\nManual restore command:\n  {cmd}",
                            backup.display()
                        ),
                        Some(backup),
                        Some(cmd),
                    )
                } else {
                    (
                        format!(
                            "The backup was moved to {}, but its SHA-256 checksum did not match the previous executable. Do not trust the restored binary; reinstall OPM from a verified release archive.",
                            installed.display()
                        ),
                        None,
                        None,
                    )
                };
                let message = format!(
                    "Replacement verification failed ({verify_error}) AND automatic rollback failed ({rollback_error}). {recovery}"
                );
                *failure_state = Some(ReplacementFailure {
                    message: message.clone(),
                    code: ErrorCode::RollbackFailed,
                    critical: true,
                    recovery: Some(recovery),
                    rollback_restored: false,
                    backup_path: saved_backup_path,
                    manual_restore_command: restore_cmd,
                });
                return Err(message);
            }
        }
    }

    let backup_cleaned = fs::remove_file(&backup).is_ok();

    Ok(ReplacementReport {
        installed_path: installed.to_path_buf(),
        previous_sha256,
        new_sha256: candidate_hash,
        backup_cleaned,
    })
}

/// Replace the OPM executable and runtime assets as one atomic transaction.
///
/// Order:
/// 1. Stage, back up, and swap executable (preserving executable backup).
/// 2. Verify executable (`verify_exe`).
/// 3. If `archive_path` is provided, stage, verify, and swap runtime assets (keeping asset backup).
/// 4. Post-swap verify runtime assets (`verify_runtime_assets` / `verify_audio_directory`).
/// 5. If ANY step fails, roll back assets first (including partial swaps), then roll back executable.
/// 6. Only after both executable and runtime assets succeed and verify are backups removed.
#[allow(clippy::too_many_arguments)]
pub fn replace_executable_with_assets_transaction<F, G, C>(
    installed: &Path,
    candidate: &Path,
    expected_candidate_sha256: &str,
    archive_path: Option<&Path>,
    target_share_dir: &Path,
    target_version: &str,
    verify_exe: F,
    on_cancel_gate: G,
    on_recovery: C,
) -> Result<(ReplacementReport, Option<usize>), ReplacementFailure>
where
    F: FnOnce(&Path) -> Result<(), String>,
    G: FnMut(&RecoveryContext) -> RecoveryDecision,
    C: FnMut(RecoveryEvent),
{
    let mut installed_assets: Option<usize> = None;
    let report = replace_executable_safely_with_cancellation(
        installed,
        candidate,
        expected_candidate_sha256,
        |exe_path| {
            // 1. Verify replacement executable first.
            verify_exe(exe_path)?;

            // 2. Stage, verify, and swap runtime assets while executable backup is STILL held.
            if let Some(archive) = archive_path {
                let mut asset_tx = crate::runtime_assets::begin_runtime_assets_transaction(
                    archive,
                    target_share_dir,
                    target_version,
                )
                .map_err(|e| format!("Runtime asset update failed: {e}"))?;

                // 3. Post-swap integrity verification of the live destination.
                let manifest_file =
                    target_share_dir.join(crate::runtime_assets::RUNTIME_MANIFEST_FILENAME);
                if manifest_file.is_file() {
                    let check = crate::runtime_assets::verify_runtime_assets(
                        target_share_dir,
                        target_version,
                    );
                    if !check.is_ok() {
                        let rb = asset_tx.rollback();
                        let rb_note = rb.err().map(|e| format!("; {e}")).unwrap_or_default();
                        return Err(format!(
                            "Post-install runtime asset verification failed: {}{rb_note}",
                            check.issues.join("; ")
                        ));
                    }
                } else if target_share_dir.join("audio").is_dir() {
                    let check = crate::audio_assets::verify_audio_directory(
                        &target_share_dir.join("audio"),
                        target_version,
                    );
                    if !check.is_ok() {
                        let rb = asset_tx.rollback();
                        let rb_note = rb.err().map(|e| format!("; {e}")).unwrap_or_default();
                        return Err(format!(
                            "Post-install audio verification failed: {}{rb_note}",
                            check
                                .issues
                                .iter()
                                .map(|i| i.description())
                                .collect::<Vec<_>>()
                                .join("; ")
                        ));
                    }
                }

                // 4. Only commit assets after both binary AND asset verification passed.
                installed_assets = Some(asset_tx.commit());
            }

            Ok(())
        },
        on_cancel_gate,
        on_recovery,
    )?;

    Ok((report, installed_assets))
}

/// Write bytes cleanly to a path (helper for tests and metadata writing).
#[allow(dead_code)]
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temp = parent.join(format!(".tmp.{}.write", std::process::id()));
    let mut f = File::create(&temp).map_err(|e| e.to_string())?;
    f.write_all(bytes).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&temp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct MockUpdateSource {
        release: Result<Option<DetailedRelease>, String>,
        text_assets: HashMap<String, Result<String, String>>,
    }

    impl UpdateSource for MockUpdateSource {
        fn fetch_latest_release(&self) -> Result<Option<DetailedRelease>, String> {
            self.release.clone()
        }

        fn fetch_text_asset(&self, url: &str, _max_bytes: usize) -> Result<String, String> {
            self.text_assets
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(format!("Unexpected asset URL: {url}")))
        }
    }

    fn sample_release(
        version: &str,
        body: &str,
        assets: Vec<UpstreamReleaseAsset>,
    ) -> DetailedRelease {
        DetailedRelease {
            release: UpstreamRelease {
                version: version.into(),
                title: Some(format!("OPM {version}")),
                published_at: Some("2026-12-21T10:30:00Z".into()),
                url: Some(format!(
                    "https://github.com/Reingl/OPM/releases/tag/v{version}"
                )),
                release_notes: body.into(),
            },
            assets,
        }
    }

    fn sample_asset(name: &str, size: u64, digest: Option<&str>) -> UpstreamReleaseAsset {
        UpstreamReleaseAsset {
            name: name.into(),
            size,
            download_url: format!("https://example.com/assets/{name}"),
            content_type: None,
            digest: digest.map(str::to_string),
        }
    }

    const VALID_CHANGELOG: &str = r#"
format_version = 1
package = "opm"
version = "0.2.0"
summary = "Self-update preview and faster verified downloads."

[changes]
features = ["Dependency resolution", "Transparent self-update preview"]
fixes = ["Fixed release asset verification"]
improvements = ["Improved download performance"]
breaking_changes = ["Removed deprecated legacy flag"]
security = ["Hardened archive extraction path validation"]
deprecated = ["Legacy config alias"]
removed = ["Unused temporary helper"]
other = ["Updated README documentation"]
"#;

    fn temp_dir(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("opm-su-{name}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_newer_release_with_structured_changelog() {
        let assets = vec![
            sample_asset("opm-0.2.0-android-aarch64.tar.gz", 4_400_000, None),
            sample_asset("opm-0.2.0-android-aarch64.tar.gz.sha256", 98, None),
            sample_asset("opm-changelog.toml", 512, None),
        ];

        let mut texts = HashMap::new();
        texts.insert(
            "https://example.com/assets/opm-changelog.toml".into(),
            Ok(VALID_CHANGELOG.into()),
        );

        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets))),
            text_assets: texts,
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert_eq!(plan.status, AuditStatus::UpdateAvailable);
        assert_eq!(plan.available_version.as_deref(), Some("0.2.0"));
        assert_eq!(plan.release_date.as_deref(), Some("2026-12-21"));
        assert!(plan.compatible);
        assert!(plan.checksum_available);

        match plan.changelog {
            ChangelogStatus::Structured(cl) => {
                assert_eq!(cl.changes.features.len(), 2);
                assert_eq!(cl.changes.breaking_changes.len(), 1);
                assert_eq!(cl.changes.security.len(), 1);
                assert_eq!(cl.changes.deprecated.len(), 1);
                assert_eq!(cl.changes.removed.len(), 1);
            }
            other => panic!("Expected structured changelog, got {other:?}"),
        }
    }

    #[test]
    fn detects_already_up_to_date() {
        let assets = vec![sample_asset("opm-0.1.0-android-aarch64.tar.gz", 1024, None)];
        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.1.0", "", assets))),
            text_assets: HashMap::new(),
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert_eq!(plan.status, AuditStatus::UpToDate);
    }

    #[test]
    fn reports_missing_changelog_without_fabricating() {
        let assets = vec![sample_asset("opm-0.2.0-android-aarch64.tar.gz", 1024, None)];
        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets))),
            text_assets: HashMap::new(),
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert_eq!(plan.status, AuditStatus::UpdateAvailable);
        assert!(matches!(plan.changelog, ChangelogStatus::Missing));
    }

    #[test]
    fn reports_invalid_changelog_when_malformed() {
        let assets = vec![
            sample_asset("opm-0.2.0-android-aarch64.tar.gz", 1024, None),
            sample_asset("opm-changelog.toml", 120, None),
        ];

        let mut texts = HashMap::new();
        texts.insert(
            "https://example.com/assets/opm-changelog.toml".into(),
            Ok("not valid toml {{{".into()),
        );

        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets))),
            text_assets: texts,
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        match plan.changelog {
            ChangelogStatus::Invalid { reason, source } => {
                assert_eq!(source, "opm-changelog.toml");
                assert!(reason.contains("Malformed"));
            }
            other => panic!("Expected invalid changelog, got {other:?}"),
        }
    }

    #[test]
    fn reports_invalid_changelog_on_version_or_package_mismatch() {
        let assets = vec![
            sample_asset("opm-0.3.0-android-aarch64.tar.gz", 1024, None),
            sample_asset("opm-changelog.toml", 512, None),
        ];

        let mut texts = HashMap::new();
        texts.insert(
            "https://example.com/assets/opm-changelog.toml".into(),
            Ok(VALID_CHANGELOG.into()), // version is 0.2.0, release is 0.3.0
        );

        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.3.0", "", assets))),
            text_assets: texts,
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        match plan.changelog {
            ChangelogStatus::Invalid { reason, .. } => {
                assert!(reason.contains("does not match release version"));
            }
            other => panic!("Expected invalid changelog, got {other:?}"),
        }
    }

    #[test]
    fn rejects_incompatible_platform_strictly() {
        let assets = vec![
            sample_asset("opm-0.2.0-linux-aarch64.tar.gz", 2048, None),
            sample_asset("opm-0.2.0-linux-x86_64.tar.gz", 2048, None),
        ];

        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets))),
            text_assets: HashMap::new(),
        };

        // Must NOT match linux-aarch64 on android-aarch64!
        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert!(!plan.compatible);
        assert!(plan.asset.is_none());
        assert_eq!(plan.available_platforms.len(), 2);
        assert!(
            plan.incompatibility_reason
                .unwrap()
                .contains("Android ARM64")
        );
    }

    #[test]
    fn parses_checksum_formats_and_rejects_mismatch() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_checksum_file(
                &format!("{hash}  opm-0.2.0-android-aarch64.tar.gz\n"),
                "opm-0.2.0-android-aarch64.tar.gz"
            )
            .unwrap(),
            hash
        );
        assert_eq!(
            parse_checksum_file(
                &format!("{hash} *opm-0.2.0-android-aarch64.tar.gz\n"),
                "opm-0.2.0-android-aarch64.tar.gz"
            )
            .unwrap(),
            hash
        );
        assert_eq!(
            parse_checksum_file(&hash, "opm-0.2.0-android-aarch64.tar.gz").unwrap(),
            hash
        );
        assert!(
            parse_checksum_file(
                &format!("{hash}  other-file.tar.gz\n"),
                "opm-0.2.0-android-aarch64.tar.gz"
            )
            .is_err()
        );
        assert!(parse_checksum_file("not-a-hash", "opm-0.2.0-android-aarch64.tar.gz").is_err());
    }

    #[test]
    fn resolve_expected_sha256_detects_source_disagreement() {
        let good = "a".repeat(64);
        let bad = "b".repeat(64);
        let asset = sample_asset(
            "opm-0.2.0-android-aarch64.tar.gz",
            1024,
            Some(&format!("sha256:{bad}")),
        );
        let cs = sample_asset("opm-0.2.0-android-aarch64.tar.gz.sha256", 98, None);

        let mut texts = HashMap::new();
        texts.insert(
            cs.download_url.clone(),
            Ok(format!("{good}  {}\n", asset.name)),
        );

        let source = MockUpdateSource {
            release: Ok(None),
            text_assets: texts,
        };

        let err = resolve_expected_sha256(&source, &asset, Some(&cs)).unwrap_err();
        assert!(err.contains("mismatch"));
    }

    #[test]
    fn resolve_expected_sha256_refuses_unverified_release() {
        let asset = sample_asset("opm-0.2.0-android-aarch64.tar.gz", 1024, None);
        let source = MockUpdateSource {
            release: Ok(None),
            text_assets: HashMap::new(),
        };

        let err = resolve_expected_sha256(&source, &asset, None).unwrap_err();
        assert!(err.contains("unverified"));
    }

    #[test]
    fn replaces_executable_safely_and_verifies() {
        let dir = temp_dir("replace-ok");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");

        fs::write(&installed, b"old-opm-binary").unwrap();
        fs::write(&candidate, b"new-opm-binary").unwrap();
        ensure_executable_permissions(&installed).unwrap();
        ensure_executable_permissions(&candidate).unwrap();

        let new_hash = sha256_file(&candidate).unwrap();
        let report = replace_executable_safely(&installed, &candidate, &new_hash, |path| {
            assert_eq!(fs::read(path).unwrap(), b"new-opm-binary");
            Ok(())
        })
        .unwrap();

        assert_eq!(fs::read(&installed).unwrap(), b"new-opm-binary");
        assert_eq!(report.new_sha256, new_hash);
        assert!(report.backup_cleaned);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_invalid_checksum_without_touching_installed() {
        let dir = temp_dir("bad-hash");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");

        fs::write(&installed, b"old-opm-binary").unwrap();
        fs::write(&candidate, b"new-opm-binary").unwrap();

        let wrong_hash = "0".repeat(64);
        let err =
            replace_executable_safely(&installed, &candidate, &wrong_hash, |_| Ok(())).unwrap_err();

        assert!(err.contains("SHA-256 mismatch"));
        assert_eq!(fs::read(&installed).unwrap(), b"old-opm-binary");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recovery_events_report_successful_rollback_in_order() {
        let dir = temp_dir("recovery-events-success");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");

        fs::write(&installed, b"original-working-opm").unwrap();
        fs::write(&candidate, b"broken-new-opm").unwrap();
        ensure_executable_permissions(&installed).unwrap();

        let candidate_hash = sha256_file(&candidate).unwrap();
        let mut events = Vec::new();

        let failure = replace_executable_safely_detailed_with_recovery(
            &installed,
            &candidate,
            &candidate_hash,
            |_| Err("simulated verification failure".into()),
            |event| events.push(event),
        )
        .unwrap_err();

        assert_eq!(
            events,
            vec![RecoveryEvent::Started, RecoveryEvent::Succeeded]
        );
        assert!(failure.rollback_restored);
        assert!(!failure.critical);
        assert_eq!(fs::read(&installed).unwrap(), b"original-working-opm");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recovery_events_report_failed_rollback_and_preserve_backup() {
        let dir = temp_dir("recovery-events-failure");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");
        let backup = dir.join(format!(".opm.{}.backup", std::process::id()));

        fs::write(&installed, b"original-working-opm").unwrap();
        fs::write(&candidate, b"broken-new-opm").unwrap();
        ensure_executable_permissions(&installed).unwrap();

        let candidate_hash = sha256_file(&candidate).unwrap();
        let mut events = Vec::new();

        let failure = replace_executable_safely_detailed_with_recovery(
            &installed,
            &candidate,
            &candidate_hash,
            |path| {
                fs::remove_file(path).unwrap();
                fs::create_dir(path).unwrap();
                Err("simulated verification failure".into())
            },
            |event| events.push(event),
        )
        .unwrap_err();

        assert_eq!(events, vec![RecoveryEvent::Started, RecoveryEvent::Failed]);
        assert_eq!(failure.code, ErrorCode::RollbackFailed);
        assert!(failure.critical);
        assert!(!failure.rollback_restored);
        assert!(backup.is_file());
        assert!(failure.recovery.as_deref().unwrap().contains("Preserve it"));

        // Clean up only this test's temporary files.
        fs::remove_dir_all(&installed).unwrap();
        fs::remove_file(&backup).unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rolls_back_when_post_replacement_verification_fails() {
        let dir = temp_dir("rollback");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");

        fs::write(&installed, b"original-working-opm").unwrap();
        fs::write(&candidate, b"broken-new-opm").unwrap();
        ensure_executable_permissions(&installed).unwrap();

        let new_hash = sha256_file(&candidate).unwrap();
        let err = replace_executable_safely(&installed, &candidate, &new_hash, |_| {
            Err("simulated crash on --version".into())
        })
        .unwrap_err();

        assert!(err.contains("restored cleanly"));
        assert_eq!(fs::read(&installed).unwrap(), b"original-working-opm");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_binary_safely_from_tar_gz() {
        let dir = temp_dir("extract");
        let payload = dir.join("payload");
        let dist = dir.join("dist");
        let out = dir.join("out");
        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(payload.join("bin/opm"), b"fake-opm-exe").unwrap();

        let archive = crate::package_archive::build_package_archive(
            &payload, &dist, "opm", "0.2.0", "android", "aarch64",
        )
        .unwrap();

        let extracted = extract_binary_from_tar_gz(&archive.archive_path, &out, "android").unwrap();
        assert_eq!(fs::read(&extracted).unwrap(), b"fake-opm-exe");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn release_archive_can_be_installed_through_the_real_update_pipeline() {
        let dir = temp_dir("release-update-e2e");
        let payload = dir.join("payload");
        let dist = dir.join("dist");
        let extracted_dir = dir.join("extracted");
        let installed = dir.join("installed").join("opm");

        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::create_dir_all(&extracted_dir).unwrap();
        fs::create_dir_all(installed.parent().unwrap()).unwrap();

        // Simulate the currently installed OPM executable.
        fs::write(&installed, "#!/bin/sh\nprintf '%s\\n' 'opm 0.1.0'\n").unwrap();
        ensure_executable_permissions(&installed).unwrap();

        // Build a real package archive containing the replacement executable.
        let packaged_binary = payload.join("bin").join("opm");
        fs::write(&packaged_binary, "#!/bin/sh\nprintf '%s\\n' 'opm 0.2.0'\n").unwrap();

        let archive = crate::package_archive::build_package_archive(
            &payload, &dist, "opm", "0.2.0", "android", "aarch64",
        )
        .unwrap();

        // Extract the executable using the production updater's extraction path.
        let candidate =
            extract_binary_from_tar_gz(&archive.archive_path, &extracted_dir, "android").unwrap();
        ensure_executable_permissions(&candidate).unwrap();

        // Verify the candidate's version and checksum before replacement.
        assert_eq!(
            verify_executable_version(&candidate, "0.2.0").unwrap(),
            "opm 0.2.0"
        );
        let candidate_hash = crate::receipts::sha256_file(&candidate).unwrap();

        // Exercise the same safe replacement function used by the CLI updater.
        let report = replace_executable_safely(&installed, &candidate, &candidate_hash, |path| {
            verify_executable_version(path, "0.2.0").map(|_| ())
        })
        .unwrap();

        assert_eq!(report.installed_path, installed);
        assert_eq!(report.new_sha256, candidate_hash);
        assert_eq!(
            verify_executable_version(&installed, "0.2.0").unwrap(),
            "opm 0.2.0"
        );

        // Successful replacement should clean up its recovery backup.
        assert!(report.backup_cleaned);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fails_gracefully_on_provider_error() {
        let source = MockUpdateSource {
            release: Err("network unreachable".into()),
            text_assets: HashMap::new(),
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert_eq!(plan.status, AuditStatus::CheckFailed);
        assert_eq!(plan.error.as_deref(), Some("network unreachable"));
    }

    #[test]
    fn falls_back_to_release_body_notes_with_security_and_breaking() {
        let body = r#"
## New Features
- Added self-update preview

## Security Fixes
- Enforced strict checksum verification

## Breaking Changes
- Dropped legacy flag
"#;
        let assets = vec![sample_asset("opm-0.2.0-android-aarch64.tar.gz", 1024, None)];
        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", body, assets))),
            text_assets: HashMap::new(),
        };

        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        match plan.changelog {
            ChangelogStatus::ReleaseNotes(notes) => {
                assert_eq!(notes.features, vec!["Added self-update preview"]);
                assert_eq!(
                    notes.security,
                    vec!["Enforced strict checksum verification"]
                );
                assert_eq!(notes.breaking_changes, vec!["Dropped legacy flag"]);
            }
            other => panic!("Expected ReleaseNotes, got {other:?}"),
        }
    }

    #[test]
    fn verifies_real_executable_script_version() {
        #[cfg(unix)]
        {
            let dir = temp_dir("verify-script");
            let script = dir.join("opm");
            fs::write(&script, "#!/bin/sh\necho 'opm 0.2.0'\n").unwrap();
            ensure_executable_permissions(&script).unwrap();

            let result = verify_executable_version(&script, "0.2.0").unwrap();
            assert_eq!(result, "opm 0.2.0");

            let mismatch = verify_executable_version(&script, "0.3.0").unwrap_err();
            assert!(mismatch.contains("Version mismatch"));

            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn failed_replacement_leaves_installed_binary_untouched() {
        let dir = temp_dir("failed-replace");
        let installed = dir.join("opm");
        let missing_candidate = dir.join("does-not-exist");

        fs::write(&installed, b"keep-me-intact").unwrap();
        let err =
            replace_executable_safely(&installed, &missing_candidate, &"a".repeat(64), |_| Ok(()))
                .unwrap_err();

        assert!(err.contains("does not exist"));
        assert_eq!(fs::read(&installed).unwrap(), b"keep-me-intact");

        // Verify unreadable/non-executable candidate fails safely in verify_executable_version.
        #[cfg(unix)]
        {
            let bad = dir.join("bad-opm");
            fs::write(&bad, "#!/bin/sh\necho 'garbage'\n").unwrap();
            ensure_executable_permissions(&bad).unwrap();
            let err = verify_executable_version(&bad, "0.2.0").unwrap_err();
            assert!(err.contains("Unexpected --version output"));
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_path_traversal_and_symlinks_in_tar_gz() {
        let dir = temp_dir("unsafe-tar");
        let archive_path = dir.join("evil.tar.gz");
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();

        {
            let file = File::create(&archive_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);

            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            builder.append_link(&mut header, "opm", "/bin/sh").unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let err = extract_binary_from_tar_gz(&archive_path, &out, "android").unwrap_err();
        assert!(err.contains("link"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_duplicate_android_arm64_assets() {
        let assets = vec![
            sample_asset("opm-0.2.0-android-aarch64.tar.gz", 1024, None),
            sample_asset("opm-0.2.0-android-arm64.tar.gz", 1024, None),
        ];

        let err = select_compatible_asset(&assets, "android", "aarch64").unwrap_err();
        assert!(err.contains("Ambiguous"));
        assert!(err.contains("Android ARM64"));
        assert!(err.contains("opm-0.2.0-android-aarch64.tar.gz"));
        assert!(err.contains("opm-0.2.0-android-arm64.tar.gz"));

        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets))),
            text_assets: HashMap::new(),
        };
        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert!(!plan.compatible);
        assert!(plan.asset.is_none());
        assert!(plan.incompatibility_reason.unwrap().contains("Ambiguous"));
    }

    #[test]
    fn rejects_duplicate_linux_arm64_assets() {
        let assets = vec![
            sample_asset("opm-0.2.0-linux-aarch64.tar.gz", 1024, None),
            sample_asset("opm-0.2.0-linux-aarch64", 2048, None),
        ];

        let err = select_compatible_asset(&assets, "linux", "aarch64").unwrap_err();
        assert!(err.contains("Ambiguous"));
        assert!(err.contains("Linux ARM64"));
    }

    #[test]
    fn supports_exact_and_generic_checksum_files_and_rejects_ambiguity() {
        let asset_name = "opm-0.2.0-android-aarch64.tar.gz";

        // Exact match takes precedence over generic files.
        let with_exact = vec![
            sample_asset(&format!("{asset_name}.sha256"), 98, None),
            sample_asset("SHA256SUMS", 128, None),
            sample_asset("checksums.txt", 128, None),
        ];
        assert_eq!(
            find_checksum_asset(&with_exact, asset_name)
                .unwrap()
                .unwrap()
                .name,
            format!("{asset_name}.sha256")
        );

        // Multiple exact matches must fail.
        let dup_exact = vec![
            sample_asset(&format!("{asset_name}.sha256"), 98, None),
            sample_asset(&format!("{asset_name}.SHA256"), 98, None),
        ];
        assert!(
            find_checksum_asset(&dup_exact, asset_name)
                .unwrap_err()
                .contains("multiple exact matches")
        );

        // Single generic files are each supported.
        for generic in ["SHA256SUMS", "SHA256SUMS.txt", "checksums.txt"] {
            let assets = vec![sample_asset(generic, 128, None)];
            assert_eq!(
                find_checksum_asset(&assets, asset_name)
                    .unwrap()
                    .unwrap()
                    .name,
                generic
            );
        }

        // Multiple generic files without an exact match must fail.
        let dup_generic = vec![
            sample_asset("SHA256SUMS", 128, None),
            sample_asset("checksums.txt", 128, None),
        ];
        let err = find_checksum_asset(&dup_generic, asset_name).unwrap_err();
        assert!(err.contains("multiple generic checksum files"));

        // Ambiguous checksums must override a provider digest in planning.
        let assets_with_digest = vec![
            sample_asset(
                asset_name,
                1024,
                Some(&format!("sha256:{}", "a".repeat(64))),
            ),
            sample_asset("SHA256SUMS", 128, None),
            sample_asset("SHA256SUMS.txt", 128, None),
        ];
        let source = MockUpdateSource {
            release: Ok(Some(sample_release("0.2.0", "", assets_with_digest))),
            text_assets: HashMap::new(),
        };
        let plan = check_for_update_for_platform(&source, "0.1.0", "android", "aarch64");
        assert!(!plan.checksum_available);
        assert!(plan.error.unwrap().contains("Ambiguous checksum assets"));
    }

    #[test]
    fn preserves_preexisting_backup_and_staging_files() {
        let pid = std::process::id();
        let dir = temp_dir("preserve-backup");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");
        let backup = dir.join(format!(".opm.{pid}.backup"));
        let staging = dir.join(format!(".opm.{pid}.update"));

        fs::write(&installed, b"current-opm").unwrap();
        fs::write(&candidate, b"new-opm").unwrap();
        let new_hash = sha256_file(&candidate).unwrap();

        // Pre-existing recovery backup must never be overwritten or deleted.
        fs::write(&backup, b"precious-old-backup").unwrap();
        let err =
            replace_executable_safely(&installed, &candidate, &new_hash, |_| Ok(())).unwrap_err();
        assert!(err.contains(&backup.display().to_string()));
        assert_eq!(fs::read(&backup).unwrap(), b"precious-old-backup");
        assert_eq!(fs::read(&installed).unwrap(), b"current-opm");
        fs::remove_file(&backup).unwrap();

        // Pre-existing staging file must never be overwritten or deleted.
        fs::write(&staging, b"existing-staging").unwrap();
        let err =
            replace_executable_safely(&installed, &candidate, &new_hash, |_| Ok(())).unwrap_err();
        assert!(err.contains(&staging.display().to_string()));
        assert_eq!(fs::read(&staging).unwrap(), b"existing-staging");
        assert_eq!(fs::read(&installed).unwrap(), b"current-opm");

        let _ = fs::remove_dir_all(dir);
    }

    fn build_custom_tar_gz<F>(path: &Path, f: F)
    where
        F: FnOnce(&mut tar::Builder<flate2::write::GzEncoder<File>>),
    {
        let file = File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        f(&mut builder);
        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn rejects_hardlinks_devices_fifos_duplicates_and_traversal_in_tar_gz() {
        let dir = temp_dir("tar-security");
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();

        // Hardlink
        let hardlink = dir.join("hardlink.tar.gz");
        build_custom_tar_gz(&hardlink, |builder| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            h.set_mode(0o755);
            h.set_cksum();
            builder.append_link(&mut h, "opm", "other").unwrap();
        });
        assert!(
            extract_binary_from_tar_gz(&hardlink, &out, "linux")
                .unwrap_err()
                .contains("link")
        );

        // Character device
        let char_dev = dir.join("char.tar.gz");
        build_custom_tar_gz(&char_dev, |builder| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Char);
            h.set_size(0);
            h.set_mode(0o600);
            h.set_device_major(1).unwrap();
            h.set_device_minor(3).unwrap();
            h.set_cksum();
            builder
                .append_data(&mut h, "devnull", std::io::empty())
                .unwrap();
        });
        assert!(
            extract_binary_from_tar_gz(&char_dev, &out, "android")
                .unwrap_err()
                .contains("device")
        );

        // Block device
        let block_dev = dir.join("block.tar.gz");
        build_custom_tar_gz(&block_dev, |builder| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Block);
            h.set_size(0);
            h.set_mode(0o600);
            h.set_device_major(8).unwrap();
            h.set_device_minor(0).unwrap();
            h.set_cksum();
            builder
                .append_data(&mut h, "sda", std::io::empty())
                .unwrap();
        });
        assert!(
            extract_binary_from_tar_gz(&block_dev, &out, "linux")
                .unwrap_err()
                .contains("device")
        );

        // FIFO
        let fifo = dir.join("fifo.tar.gz");
        build_custom_tar_gz(&fifo, |builder| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Fifo);
            h.set_size(0);
            h.set_mode(0o600);
            h.set_cksum();
            builder
                .append_data(&mut h, "pipe", std::io::empty())
                .unwrap();
        });
        assert!(
            extract_binary_from_tar_gz(&fifo, &out, "android")
                .unwrap_err()
                .contains("FIFO")
        );

        // Duplicate executables (opm and bin/opm)
        let dup_out = dir.join("dup-out");
        fs::create_dir_all(&dup_out).unwrap();
        let dup = dir.join("dup.tar.gz");
        build_custom_tar_gz(&dup, |builder| {
            let data = b"binary-data";
            for name in ["opm", "bin/opm"] {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(tar::EntryType::Regular);
                h.set_size(data.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                builder.append_data(&mut h, name, &data[..]).unwrap();
            }
        });
        assert!(
            extract_binary_from_tar_gz(&dup, &dup_out, "android")
                .unwrap_err()
                .contains("multiple")
        );

        // Path traversal (write raw GNU tar header bypassing builder's path check)
        let trav = dir.join("traversal.tar.gz");
        build_custom_tar_gz(&trav, |builder| {
            let mut h = tar::Header::new_gnu();
            let raw_name = b"../opm";
            h.as_gnu_mut().unwrap().name[..raw_name.len()].copy_from_slice(raw_name);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(0);
            h.set_mode(0o755);
            h.set_cksum();
            builder.get_mut().write_all(h.as_bytes()).unwrap();
        });
        assert!(
            extract_binary_from_tar_gz(&trav, &out, "linux")
                .unwrap_err()
                .contains("Unsafe path")
        );

        // Safe directory + regular executable succeeds
        let good_out = dir.join("good-out");
        fs::create_dir_all(&good_out).unwrap();
        let good = dir.join("good.tar.gz");
        build_custom_tar_gz(&good, |builder| {
            let mut dir_h = tar::Header::new_gnu();
            dir_h.set_entry_type(tar::EntryType::Directory);
            dir_h.set_size(0);
            dir_h.set_mode(0o755);
            dir_h.set_cksum();
            builder
                .append_data(&mut dir_h, "bin", std::io::empty())
                .unwrap();

            let data = b"valid-opm";
            let mut file_h = tar::Header::new_gnu();
            file_h.set_entry_type(tar::EntryType::Regular);
            file_h.set_size(data.len() as u64);
            file_h.set_mode(0o755);
            file_h.set_cksum();
            builder
                .append_data(&mut file_h, "bin/opm", &data[..])
                .unwrap();
        });
        let extracted = extract_binary_from_tar_gz(&good, &good_out, "android").unwrap();
        assert_eq!(fs::read(&extracted).unwrap(), b"valid-opm");

        // Unsupported OS rejected explicitly
        assert!(
            extract_binary_from_tar_gz(&good, &good_out, "windows")
                .unwrap_err()
                .contains("Unsupported target operating system")
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn aborted_recovery_preserves_verified_backup_and_returns_r0003() {
        let dir = temp_dir("recovery-abort");
        let installed = dir.join("opm");
        let candidate = dir.join("bad-opm");
        let original_bytes = b"verified-original-opm-binary";
        let failed_bytes = b"broken-candidate-opm-binary";

        fs::write(&installed, original_bytes).unwrap();
        fs::write(&candidate, failed_bytes).unwrap();
        ensure_executable_permissions(&installed).unwrap();

        let original_hash = sha256_file(&installed).unwrap();
        let candidate_hash = sha256_file(&candidate).unwrap();
        let mut recovery_events = Vec::new();
        let mut seen_ctx = None;

        let failure = replace_executable_safely_with_cancellation(
            &installed,
            &candidate,
            &candidate_hash,
            |_| Err("simulated verification failure".into()),
            |ctx| {
                seen_ctx = Some(ctx.clone());
                RecoveryDecision::Abort
            },
            |event| recovery_events.push(event),
        )
        .unwrap_err();

        // Must return OPM-R0003 (RecoveryAborted) and never begin restoration.
        assert_eq!(failure.code, ErrorCode::RecoveryAborted);
        assert_eq!(failure.code.info().code, "OPM-R0003");
        assert!(failure.critical);
        assert!(!failure.rollback_restored);
        assert!(recovery_events.is_empty());

        let ctx = seen_ctx.unwrap();
        assert_eq!(ctx.previous_sha256, original_hash);
        assert_eq!(failure.backup_path.as_ref(), Some(&ctx.backup_path));

        // Original verified backup must remain intact and unchanged.
        assert!(ctx.backup_path.is_file());
        assert_eq!(fs::read(&ctx.backup_path).unwrap(), original_bytes);
        assert_eq!(sha256_file(&ctx.backup_path).unwrap(), original_hash);

        // Failed replacement must remain at installed path.
        assert_eq!(fs::read(&installed).unwrap(), failed_bytes);

        // Exact backup path and manual restore command must be provided.
        let restore_cmd = failure.manual_restore_command.as_deref().unwrap();
        assert!(restore_cmd.contains(&ctx.backup_path.display().to_string()));
        assert!(restore_cmd.contains(&installed.display().to_string()));
        assert!(
            failure
                .recovery
                .as_deref()
                .unwrap()
                .contains(&ctx.backup_path.display().to_string())
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn self_update_version_matrix_and_release_transition() {
        let matrix = [
            ("0.1.0", "0.1.1", AuditStatus::UpdateAvailable),
            ("0.1.1", "0.1.0", AuditStatus::InstalledVersionNewer),
            ("0.1.1", "0.1.12", AuditStatus::UpdateAvailable),
            ("0.1.12", "0.1.11", AuditStatus::InstalledVersionNewer),
            ("0.1.12", "0.1.13", AuditStatus::UpdateAvailable),
            ("0.1.13", "0.1.12", AuditStatus::InstalledVersionNewer),
            ("0.1.12", "0.1.12", AuditStatus::UpToDate),
            ("0.1.12", "0.2.0", AuditStatus::UpdateAvailable),
            // Transition around published v0.1.12
            ("0.1.11", "0.1.12", AuditStatus::UpdateAvailable),
            // Multi-digit & prerelease & leading v
            ("0.9.9", "0.10.0", AuditStatus::UpdateAvailable),
            ("0.1.12-rc.1", "0.1.12", AuditStatus::UpdateAvailable),
            ("v0.1.13", "v0.1.12", AuditStatus::InstalledVersionNewer),
        ];

        let sha = "a".repeat(64);
        for (installed, upstream, expected) in matrix {
            let clean_up = crate::audit::normalize_version_str(upstream);
            let asset_name = format!("opm-{clean_up}-android-aarch64.tar.gz");
            let assets = vec![sample_asset(
                &asset_name,
                4_194_304,
                Some(&format!("sha256:{sha}")),
            )];
            let source = MockUpdateSource {
                release: Ok(Some(sample_release(upstream, "", assets))),
                text_assets: HashMap::new(),
            };
            let plan = check_for_update_for_platform(&source, installed, "android", "aarch64");
            assert_eq!(
                plan.status, expected,
                "installed={installed} upstream={upstream}"
            );
            // Artifact metadata & checksum MUST remain populated even when ahead of release.
            assert_eq!(plan.asset.as_ref().unwrap().size, 4_194_304);
            assert_eq!(plan.checksum_sha256.as_deref(), Some(sha.as_str()));
        }

        // Missing release tag and invalid versions fail safely as CheckFailed.
        for bad in ["", "   ", "vv0.1.12", "not-a-version"] {
            let source = MockUpdateSource {
                release: Ok(Some(sample_release(bad, "", Vec::new()))),
                text_assets: HashMap::new(),
            };
            let plan = check_for_update_for_platform(&source, "0.1.12", "android", "aarch64");
            assert_eq!(plan.status, AuditStatus::CheckFailed);
            assert!(plan.error.is_some());
        }
    }

    #[test]
    fn parse_checksum_file_rejects_conflicting_duplicate_entries() {
        let h1 = "a".repeat(64);
        let h2 = "b".repeat(64);
        let asset = "opm-0.1.12-android-aarch64.tar.gz";

        let conflicting = format!("{h1}  {asset}\n{h2}  {asset}\n");
        let err = parse_checksum_file(&conflicting, asset).unwrap_err();
        assert!(err.contains("Conflicting"));

        let identical = format!("{h1}  {asset}\n{h1} *{asset}\n");
        assert_eq!(parse_checksum_file(&identical, asset).unwrap(), h1);
    }

    #[test]
    fn rollback_reports_accurate_message_when_restored_checksum_fails() {
        let dir = temp_dir("rollback-bad-hash");
        let installed = dir.join("opm");
        let candidate = dir.join("candidate-opm");
        let backup = dir.join(format!(".opm.{}.backup", std::process::id()));

        fs::write(&installed, b"original-working-opm").unwrap();
        fs::write(&candidate, b"broken-new-opm").unwrap();
        ensure_executable_permissions(&installed).unwrap();
        let candidate_hash = sha256_file(&candidate).unwrap();

        let failure = replace_executable_safely_detailed_with_recovery(
            &installed,
            &candidate,
            &candidate_hash,
            |_| {
                // Corrupt backup after staging so rename succeeds but restored hash mismatches.
                fs::write(&backup, b"corrupted-backup-bytes").unwrap();
                Err("simulated verify failure".into())
            },
            |_| {},
        )
        .unwrap_err();

        assert_eq!(failure.code, ErrorCode::RollbackFailed);
        assert!(!failure.rollback_restored);
        // Backup was renamed onto installed, so backup_path MUST be None.
        assert!(failure.backup_path.is_none());
        assert!(failure.manual_restore_command.is_none());
        assert!(
            failure
                .recovery
                .as_deref()
                .unwrap()
                .contains("did not match")
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn self_update_rolls_back_executable_and_runtime_assets_together() {
        let dir = temp_dir("exe-and-assets-rollback");
        let bin_dir = dir.join("bin");
        let share_dir = dir.join("share/opm");
        let project = dir.join("project");
        let payload = dir.join("payload");
        let dist = dir.join("dist");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&share_dir.join("audio")).unwrap();
        fs::create_dir_all(&project.join("assets/audio")).unwrap();
        fs::create_dir_all(&payload.join("bin")).unwrap();

        let installed = bin_dir.join("opm");
        let candidate = dir.join("candidate-opm");
        fs::write(&installed, b"old-opm-bin").unwrap();
        fs::write(&candidate, b"new-opm-bin").unwrap();
        ensure_executable_permissions(&installed).unwrap();
        ensure_executable_permissions(&candidate).unwrap();
        let candidate_hash = sha256_file(&candidate).unwrap();

        // Pre-existing v1 asset
        fs::write(share_dir.join("audio/confirm.mp3"), b"old-audio").unwrap();

        // Build archive containing v2 asset compatible with 0.1.13
        fs::write(project.join("assets/audio/confirm.mp3"), b"new-audio").unwrap();
        fs::write(payload.join("bin/opm"), b"new-opm-bin").unwrap();
        crate::runtime_assets::stage_runtime_assets(
            &project,
            &payload,
            "0.1.13",
            ">=0.1.13, <1.0.0",
            true,
        )
        .unwrap();
        let archive = crate::package_archive::build_package_archive(
            &payload, &dist, "opm", "0.1.13", "android", "aarch64",
        )
        .unwrap();

        // Pass an incompatible target_version so runtime asset update fails after exe swap!
        let failure = replace_executable_with_assets_transaction(
            &installed,
            &candidate,
            &candidate_hash,
            Some(&archive.archive_path),
            &share_dir,
            "0.1.12",
            |_| Ok(()),
            |_| RecoveryDecision::Proceed,
            |_| {},
        )
        .unwrap_err();

        assert!(failure.rollback_restored);
        assert_eq!(fs::read(&installed).unwrap(), b"old-opm-bin");
        assert_eq!(
            fs::read(share_dir.join("audio/confirm.mp3")).unwrap(),
            b"old-audio"
        );

        let _ = fs::remove_dir_all(dir);
    }
}
