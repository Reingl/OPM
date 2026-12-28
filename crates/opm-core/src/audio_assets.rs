//! Audio asset discovery, manifest generation, integrity verification, and
//! unified release archive audio packaging/installation.
//!
//! This module does NOT replace or alter OPM's audio playback engine. It ensures
//! required audio files are distributed alongside the executable inside the single
//! unified OPM release archive and located reliably independent of working directory.

use crate::receipts::sha256_file;
use flate2::read::GzDecoder;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use tar::{Archive, EntryType};

pub const AUDIO_MANIFEST_FORMAT_VERSION: u32 = 1;
pub const AUDIO_MANIFEST_FILENAME: &str = "manifest.toml";
pub const AUDIO_CHECKSUMS_FILENAME: &str = "checksums.sha256";
pub const ARCHIVE_AUDIO_PREFIX: &str = "share/opm/audio";

/// Audio manifest stored at `share/opm/audio/manifest.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioManifest {
    pub format_version: u32,
    pub asset_version: String,
    pub compatible_opm: String,
    pub assets: Vec<AudioAssetEntry>,
}

/// Metadata entry for one packaged audio resource.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioAssetEntry {
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub required: bool,
}

/// Source slot from which an audio directory was resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSourceKind {
    EnvOverride,
    ConfigOverride,
    InstalledShared,
    XdgData,
    SourceTreeFallback,
}

/// Result of resolving OPM's audio directory with non-fatal override diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDiscoveryResult {
    pub directory: Option<PathBuf>,
    pub source: Option<AudioSourceKind>,
    pub warnings: Vec<String>,
}

/// Structured integrity issue detected while inspecting an audio directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioIssue {
    MissingDirectory(PathBuf),
    InvalidManifest(String),
    UnsupportedAssetVersion(String),
    IncompatibleOpmVersion {
        requirement: String,
        installed: String,
    },
    MissingAsset(String),
    SizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    CorruptedAsset {
        path: String,
        reason: String,
    },
    MissingChecksumsFile,
    ChecksumFileMismatch(String),
}

impl AudioIssue {
    pub fn description(&self) -> String {
        match self {
            Self::MissingDirectory(p) => format!("Audio directory not found: {}", p.display()),
            Self::InvalidManifest(err) => format!("Invalid audio manifest: {err}"),
            Self::UnsupportedAssetVersion(v) => {
                format!("Unsupported audio manifest format/asset version: {v}")
            }
            Self::IncompatibleOpmVersion {
                requirement,
                installed,
            } => format!(
                "Audio asset pack requires OPM {requirement}, but installed OPM is {installed}"
            ),
            Self::MissingAsset(path) => format!("Missing audio asset: {path}"),
            Self::SizeMismatch {
                path,
                expected,
                actual,
            } => format!("Size mismatch for {path}: expected {expected} bytes, found {actual}"),
            Self::ChecksumMismatch {
                path,
                expected,
                actual,
            } => format!("SHA-256 mismatch for {path}: expected {expected}, got {actual}"),
            Self::CorruptedAsset { path, reason } => {
                format!("Corrupted audio asset {path}: {reason}")
            }
            Self::MissingChecksumsFile => format!("Missing {AUDIO_CHECKSUMS_FILENAME}"),
            Self::ChecksumFileMismatch(msg) => format!("Checksums file error: {msg}"),
        }
    }
}

/// Summary of verifying an installed or staged audio directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioVerificationReport {
    pub directory: PathBuf,
    pub manifest_version: Option<String>,
    pub checked_assets: usize,
    pub ok_assets: usize,
    pub issues: Vec<AudioIssue>,
}

impl AudioVerificationReport {
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Summary returned after verifying a unified OPM release archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedArchiveReport {
    pub binary_path: String,
    pub binary_size: u64,
    pub audio_manifest: AudioManifest,
    pub verified_audio_files: usize,
    pub has_readme: bool,
    pub has_license: bool,
}

impl AudioManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != AUDIO_MANIFEST_FORMAT_VERSION {
            return Err(format!(
                "Unsupported audio manifest format version: {}",
                self.format_version
            ));
        }
        Version::parse(&self.asset_version)
            .map_err(|_| format!("Invalid audio asset_version: {}", self.asset_version))?;
        VersionReq::parse(&self.compatible_opm).map_err(|_| {
            format!(
                "Invalid compatible_opm requirement: {}",
                self.compatible_opm
            )
        })?;
        let mut seen = BTreeSet::new();
        for asset in &self.assets {
            validate_safe_rel_str(&asset.path)?;
            if asset.filename.trim().is_empty() || asset.filename.contains('/') {
                return Err(format!("Invalid asset filename: {}", asset.filename));
            }
            if !is_valid_sha256(&asset.sha256) {
                return Err(format!("Invalid SHA-256 for asset {}", asset.path));
            }
            if !seen.insert(&asset.path) {
                return Err(format!("Duplicate asset path in manifest: {}", asset.path));
            }
        }
        Ok(())
    }

    pub fn is_compatible_with(&self, opm_version: &str) -> Result<bool, String> {
        let req = VersionReq::parse(&self.compatible_opm)
            .map_err(|e| format!("Invalid compatible_opm requirement: {e}"))?;
        let current = Version::parse(opm_version)
            .map_err(|e| format!("Invalid OPM version '{opm_version}': {e}"))?;
        Ok(req.matches(&current))
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(content).map_err(|e| e.to_string())?;
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Return true if a relative path inside `assets/audio/` should be excluded from packaging.
///
/// Excludes `originals/`, the stray one-byte `TUI/Audio` placeholder, documentation files,
/// hidden/dotfiles, temporary files, and non-audio artifacts.
pub fn should_exclude_audio_path(relative: &Path) -> bool {
    let mut parts = relative.components().peekable();
    if parts.peek().is_none() {
        return true;
    }

    for component in relative.components() {
        let Component::Normal(os_name) = component else {
            return true;
        };
        let name = os_name.to_string_lossy();
        if name.starts_with('.') {
            return true;
        }
        if name.eq_ignore_ascii_case("originals") {
            return true;
        }
    }

    let file_name = match relative.file_name().and_then(|n| n.to_str()) {
        Some(n) => n,
        None => return true,
    };
    let lower = file_name.to_ascii_lowercase();

    // Exclude stray placeholder, metadata docs, and temp/backup artifacts.
    if file_name == "Audio"
        || lower == "audio.md"
        || lower == AUDIO_MANIFEST_FILENAME
        || lower == AUDIO_CHECKSUMS_FILENAME
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".bak")
        || lower.ends_with(".swp")
    {
        return true;
    }

    // Only package legitimate audio files (.mp3, .ogg, .wav, .flac, .m4a).
    let ext = relative
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    !matches!(ext.as_deref(), Some("mp3" | "ogg" | "wav" | "flac" | "m4a"))
}

/// Classify whether a given audio asset path is optional or required.
fn is_required_asset(rel_posix: &str) -> bool {
    // progress-tick.mp3 is disabled by default; intro.mp3 is optional for legacy packs.
    !matches!(rel_posix, "progress-tick.mp3" | "intro.mp3")
}

/// Recursively collect all legitimate audio asset relative paths in deterministic sorted order.
pub fn collect_audio_assets(source_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let meta = fs::symlink_metadata(source_dir)
        .map_err(|e| format!("Cannot inspect audio source directory: {e}"))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("Audio source path must be a real directory".into());
    }

    let mut collected = Vec::new();
    collect_recursive(source_dir, source_dir, &mut collected)?;
    collected.sort_by(|a, b| path_to_posix(a).cmp(&path_to_posix(b)));
    Ok(collected)
}

fn collect_recursive(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries = fs::read_dir(dir)
        .map_err(|e| format!("Cannot read audio directory {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Cannot list audio directory {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        let rel = path
            .strip_prefix(root)
            .map_err(|_| "Audio path escaped source directory".to_string())?;

        if meta.file_type().is_symlink() {
            // Never follow symlinks when staging release audio assets.
            continue;
        }
        if meta.is_dir() {
            if rel
                .components()
                .any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().eq_ignore_ascii_case("originals") || n.to_string_lossy().starts_with('.')))
            {
                continue;
            }
            collect_recursive(root, &path, out)?;
        } else if meta.is_file() && !should_exclude_audio_path(rel) {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

/// Generate a deterministic `AudioManifest` and `checksums.sha256` content for `source_dir`.
pub fn generate_manifest_and_checksums(
    source_dir: &Path,
    asset_version: &str,
    compatible_opm: &str,
) -> Result<(AudioManifest, String), String> {
    let rel_paths = collect_audio_assets(source_dir)?;
    if rel_paths.is_empty() {
        return Err(format!(
            "No eligible audio assets found in {}",
            source_dir.display()
        ));
    }

    let mut assets = Vec::with_capacity(rel_paths.len());
    let mut checksums = String::new();

    for rel in rel_paths {
        let full = source_dir.join(&rel);
        let size = fs::metadata(&full)
            .map_err(|e| format!("Cannot read metadata for {}: {e}", rel.display()))?
            .len();
        if size == 0 {
            return Err(format!("Audio asset is empty: {}", rel.display()));
        }
        let sha256 = sha256_file(&full)?;
        let posix = path_to_posix(&rel);
        let filename = rel
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Invalid UTF-8 audio filename: {}", rel.display()))?
            .to_string();

        checksums.push_str(&format!("{sha256}  {posix}\n"));
        assets.push(AudioAssetEntry {
            filename,
            path: posix.clone(),
            size,
            sha256,
            required: is_required_asset(&posix),
        });
    }

    let manifest = AudioManifest {
        format_version: AUDIO_MANIFEST_FORMAT_VERSION,
        asset_version: asset_version.to_string(),
        compatible_opm: compatible_opm.to_string(),
        assets,
    };
    manifest.validate()?;
    Ok((manifest, checksums))
}

/// Stage all required audio assets, `manifest.toml`, and `checksums.sha256` into `dest_dir`.
pub fn stage_audio_assets(
    source_dir: &Path,
    dest_dir: &Path,
    asset_version: &str,
    compatible_opm: &str,
) -> Result<AudioManifest, String> {
    let (manifest, checksums) =
        generate_manifest_and_checksums(source_dir, asset_version, compatible_opm)?;

    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "Cannot create audio staging dir {}: {e}",
            dest_dir.display()
        )
    })?;

    for asset in &manifest.assets {
        let src = source_dir.join(&asset.path);
        let dst = dest_dir.join(&asset.path);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Cannot create dir: {e}"))?;
        }
        fs::copy(&src, &dst).map_err(|e| format!("Cannot copy audio asset {}: {e}", asset.path))?;
    }

    let manifest_toml = manifest.to_toml()?;
    fs::write(dest_dir.join(AUDIO_MANIFEST_FILENAME), manifest_toml)
        .map_err(|e| format!("Cannot write {AUDIO_MANIFEST_FILENAME}: {e}"))?;
    fs::write(dest_dir.join(AUDIO_CHECKSUMS_FILENAME), checksums)
        .map_err(|e| format!("Cannot write {AUDIO_CHECKSUMS_FILENAME}: {e}"))?;

    Ok(manifest)
}

/// Verify an audio directory against its `manifest.toml` and `checksums.sha256`.
pub fn verify_audio_directory(dir: &Path, opm_version: &str) -> AudioVerificationReport {
    let mut issues = Vec::new();
    if !dir.is_dir() {
        return AudioVerificationReport {
            directory: dir.to_path_buf(),
            manifest_version: None,
            checked_assets: 0,
            ok_assets: 0,
            issues: vec![AudioIssue::MissingDirectory(dir.to_path_buf())],
        };
    }

    let manifest_path = dir.join(AUDIO_MANIFEST_FILENAME);
    let manifest_content = match fs::read_to_string(&manifest_path) {
        Ok(c) => c,
        Err(e) => {
            issues.push(AudioIssue::InvalidManifest(format!(
                "cannot read {AUDIO_MANIFEST_FILENAME}: {e}"
            )));
            return AudioVerificationReport {
                directory: dir.to_path_buf(),
                manifest_version: None,
                checked_assets: 0,
                ok_assets: 0,
                issues,
            };
        }
    };

    let manifest: AudioManifest = match toml::from_str(&manifest_content) {
        Ok(m) => m,
        Err(e) => {
            issues.push(AudioIssue::InvalidManifest(e.to_string()));
            return AudioVerificationReport {
                directory: dir.to_path_buf(),
                manifest_version: None,
                checked_assets: 0,
                ok_assets: 0,
                issues,
            };
        }
    };

    if manifest.format_version != AUDIO_MANIFEST_FORMAT_VERSION {
        issues.push(AudioIssue::UnsupportedAssetVersion(
            manifest.format_version.to_string(),
        ));
    }

    if let Err(e) = manifest.validate() {
        issues.push(AudioIssue::InvalidManifest(e));
        return AudioVerificationReport {
            directory: dir.to_path_buf(),
            manifest_version: Some(manifest.asset_version),
            checked_assets: 0,
            ok_assets: 0,
            issues,
        };
    }

    match manifest.is_compatible_with(opm_version) {
        Ok(true) => {}
        Ok(false) => issues.push(AudioIssue::IncompatibleOpmVersion {
            requirement: manifest.compatible_opm.clone(),
            installed: opm_version.to_string(),
        }),
        Err(e) => issues.push(AudioIssue::InvalidManifest(e)),
    }

    let checksums_path = dir.join(AUDIO_CHECKSUMS_FILENAME);
    let checksum_map = match fs::read_to_string(&checksums_path) {
        Ok(text) => parse_checksums_map(&text),
        Err(_) => {
            issues.push(AudioIssue::MissingChecksumsFile);
            BTreeMap::new()
        }
    };

    let mut checked = 0usize;
    let mut ok = 0usize;

    for asset in &manifest.assets {
        checked += 1;
        let path = dir.join(&asset.path);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                issues.push(AudioIssue::MissingAsset(asset.path.clone()));
                continue;
            }
            Err(e) => {
                issues.push(AudioIssue::CorruptedAsset {
                    path: asset.path.clone(),
                    reason: e.to_string(),
                });
                continue;
            }
        };

        if !meta.is_file() || meta.file_type().is_symlink() {
            issues.push(AudioIssue::CorruptedAsset {
                path: asset.path.clone(),
                reason: "expected regular file".into(),
            });
            continue;
        }

        if meta.len() == 0 {
            issues.push(AudioIssue::CorruptedAsset {
                path: asset.path.clone(),
                reason: "file is empty (0 bytes)".into(),
            });
            continue;
        }

        if meta.len() != asset.size {
            issues.push(AudioIssue::SizeMismatch {
                path: asset.path.clone(),
                expected: asset.size,
                actual: meta.len(),
            });
            continue;
        }

        let actual_hash = match sha256_file(&path) {
            Ok(h) => h,
            Err(e) => {
                issues.push(AudioIssue::CorruptedAsset {
                    path: asset.path.clone(),
                    reason: e,
                });
                continue;
            }
        };

        if !actual_hash.eq_ignore_ascii_case(&asset.sha256) {
            issues.push(AudioIssue::ChecksumMismatch {
                path: asset.path.clone(),
                expected: asset.sha256.clone(),
                actual: actual_hash,
            });
            continue;
        }

        if !checksum_map.is_empty() {
            match checksum_map.get(&asset.path) {
                Some(sum) if sum.eq_ignore_ascii_case(&asset.sha256) => {}
                Some(_) => issues.push(AudioIssue::ChecksumFileMismatch(format!(
                    "{} disagrees with manifest",
                    asset.path
                ))),
                None => issues.push(AudioIssue::ChecksumFileMismatch(format!(
                    "{} missing from {AUDIO_CHECKSUMS_FILENAME}",
                    asset.path
                ))),
            }
        }

        ok += 1;
    }

    AudioVerificationReport {
        directory: dir.to_path_buf(),
        manifest_version: Some(manifest.asset_version),
        checked_assets: checked,
        ok_assets: ok,
        issues,
    }
}

/// Resolve the audio directory following strict, working-directory-independent priority:
/// 1. Explicit `OPM_AUDIO_DIR` env var
/// 2. User-configured `[audio].directory`
/// 3. Installed shared audio directory relative to executable (`<exe>/share/opm/audio`, `<exe>/../share/opm/audio`)
/// 4. XDG / OPM data directory (`<data_dir>/audio`)
/// 5. Source-tree / development fallback (`<cwd>/assets/audio`, `<cwd>/share/opm/audio`, `<exe>/assets/audio`)
pub fn resolve_audio_directory(
    env_dir: Option<&str>,
    config_dir: Option<&str>,
    exe_path: Option<&Path>,
    data_dir: &Path,
    cwd: Option<&Path>,
) -> AudioDiscoveryResult {
    let mut warnings = Vec::new();

    if let Some(raw) = env_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            return AudioDiscoveryResult {
                directory: Some(path),
                source: Some(AudioSourceKind::EnvOverride),
                warnings,
            };
        }
        warnings.push(format!(
            "OPM_AUDIO_DIR points to an invalid or missing directory: {raw}"
        ));
    }

    if let Some(raw) = config_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            return AudioDiscoveryResult {
                directory: Some(path),
                source: Some(AudioSourceKind::ConfigOverride),
                warnings,
            };
        }
        warnings.push(format!(
            "Configured audio.directory points to an invalid or missing directory: {raw}"
        ));
    }

    if let Some(exe) = exe_path {
        if let Some(parent) = exe.parent() {
            let candidates = [
                Some(parent.join("share/opm/audio")),
                parent.parent().map(|p| p.join("share/opm/audio")),
            ];
            for candidate in candidates.into_iter().flatten() {
                if candidate.is_dir() {
                    return AudioDiscoveryResult {
                        directory: Some(candidate),
                        source: Some(AudioSourceKind::InstalledShared),
                        warnings,
                    };
                }
            }
        }
    }

    let xdg_candidate = data_dir.join("audio");
    if xdg_candidate.is_dir() {
        return AudioDiscoveryResult {
            directory: Some(xdg_candidate),
            source: Some(AudioSourceKind::XdgData),
            warnings,
        };
    }

    if let Some(cwd) = cwd {
        for candidate in [cwd.join("assets/audio"), cwd.join("share/opm/audio")] {
            if candidate.is_dir() {
                return AudioDiscoveryResult {
                    directory: Some(candidate),
                    source: Some(AudioSourceKind::SourceTreeFallback),
                    warnings,
                };
            }
        }
    }

    if let Some(exe) = exe_path {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("assets/audio");
            if candidate.is_dir() {
                return AudioDiscoveryResult {
                    directory: Some(candidate),
                    source: Some(AudioSourceKind::SourceTreeFallback),
                    warnings,
                };
            }
        }
    }

    AudioDiscoveryResult {
        directory: None,
        source: None,
        warnings,
    }
}

/// Verify a unified OPM release archive contains `bin/opm`, valid audio manifest & checksums,
/// every listed audio file with matching size & SHA-256, and NO excluded files.
pub fn verify_unified_archive(
    archive_path: &Path,
    expected_opm_version: &str,
) -> Result<UnifiedArchiveReport, String> {
    let file = File::open(archive_path).map_err(|e| {
        format!(
            "Cannot open release archive {}: {e}",
            archive_path.display()
        )
    })?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    let mut binary: Option<(String, u64)> = None;
    let mut manifest_text: Option<String> = None;
    let mut checksums_text: Option<String> = None;
    let mut audio_entries: BTreeMap<String, (u64, String)> = BTreeMap::new();
    let mut has_readme = false;
    let mut has_license = false;
    let mut seen = BTreeSet::new();
    let mut scanned_entries = 0usize;
    let mut total_expanded_bytes = 0u64;
    const MAX_ARCHIVE_ENTRIES: usize = 10_000;
    const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;

    for entry in archive
        .entries()
        .map_err(|e| format!("Invalid release archive: {e}"))?
    {
        scanned_entries += 1;
        if scanned_entries > MAX_ARCHIVE_ENTRIES {
            return Err(format!(
                "Release archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
            ));
        }
        let mut entry = entry.map_err(|e| format!("Corrupt archive entry: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("Invalid path in release archive: {e}"))?
            .into_owned();
        if path.is_absolute()
            || path
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(format!(
                "Unsafe path in release archive: {}",
                path.display()
            ));
        }
        let posix = path_to_posix(&path);
        if !seen.insert(posix.clone()) {
            return Err(format!("Duplicate entry in release archive: {posix}"));
        }

        let entry_type = entry.header().entry_type();
        if entry_type == EntryType::Directory {
            continue;
        }
        if entry_type != EntryType::Regular {
            return Err(format!(
                "Unsupported entry type in release archive: {posix}"
            ));
        }

        if posix.contains("/originals/") || posix.ends_with("/TUI/Audio") || posix == "TUI/Audio" {
            return Err(format!(
                "Excluded development/placeholder file found in release archive: {posix}"
            ));
        }
        if posix.ends_with(".tmp") || posix.ends_with(".part") || posix.ends_with(".bak") {
            return Err(format!("Temporary file found in release archive: {posix}"));
        }

        if posix == "bin/opm" {
            let size = entry
                .header()
                .size()
                .map_err(|e| format!("Cannot read bin/opm size: {e}"))?;
            if size == 0 {
                return Err("Release archive bin/opm is empty".into());
            }
            total_expanded_bytes = total_expanded_bytes
                .checked_add(size)
                .ok_or("Release archive size overflow")?;
            if total_expanded_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
                return Err(format!(
                    "Release archive exceeds maximum decompressed size ({MAX_ARCHIVE_EXPANDED_BYTES} bytes)"
                ));
            }
            binary = Some((posix, size));
            continue;
        }

        if posix.eq_ignore_ascii_case("README.md") {
            has_readme = true;
            continue;
        }
        if posix.eq_ignore_ascii_case("LICENSE") {
            has_license = true;
            continue;
        }

        if let Some(rel) = posix.strip_prefix(&format!("{ARCHIVE_AUDIO_PREFIX}/")) {
            let remaining = MAX_ARCHIVE_EXPANDED_BYTES.saturating_sub(total_expanded_bytes);
            if rel == AUDIO_MANIFEST_FILENAME {
                let mut text = String::new();
                let n = std::io::Read::read_to_string(
                    &mut std::io::Read::take(&mut entry, remaining.saturating_add(1)),
                    &mut text,
                )
                .map_err(|e| format!("Cannot read archive audio manifest: {e}"))?
                    as u64;
                total_expanded_bytes = total_expanded_bytes.saturating_add(n);
                if total_expanded_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
                    return Err(format!(
                        "Release archive exceeds maximum decompressed size ({MAX_ARCHIVE_EXPANDED_BYTES} bytes)"
                    ));
                }
                manifest_text = Some(text);
            } else if rel == AUDIO_CHECKSUMS_FILENAME {
                let mut text = String::new();
                let n = std::io::Read::read_to_string(
                    &mut std::io::Read::take(&mut entry, remaining.saturating_add(1)),
                    &mut text,
                )
                .map_err(|e| format!("Cannot read archive audio checksums: {e}"))?
                    as u64;
                total_expanded_bytes = total_expanded_bytes.saturating_add(n);
                if total_expanded_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
                    return Err(format!(
                        "Release archive exceeds maximum decompressed size ({MAX_ARCHIVE_EXPANDED_BYTES} bytes)"
                    ));
                }
                checksums_text = Some(text);
            } else {
                let (size, sha256) = hash_reader(&mut std::io::Read::take(
                    &mut entry,
                    remaining.saturating_add(1),
                ))?;
                total_expanded_bytes = total_expanded_bytes.saturating_add(size);
                if total_expanded_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
                    return Err(format!(
                        "Release archive exceeds maximum decompressed size ({MAX_ARCHIVE_EXPANDED_BYTES} bytes)"
                    ));
                }
                audio_entries.insert(rel.to_string(), (size, sha256));
            }
        }
    }

    let (binary_path, binary_size) = binary
        .ok_or_else(|| "Release archive is missing required bin/opm executable".to_string())?;
    let manifest_text = manifest_text.ok_or_else(|| {
        format!("Release archive is missing {ARCHIVE_AUDIO_PREFIX}/{AUDIO_MANIFEST_FILENAME}")
    })?;
    let checksums_text = checksums_text.ok_or_else(|| {
        format!("Release archive is missing {ARCHIVE_AUDIO_PREFIX}/{AUDIO_CHECKSUMS_FILENAME}")
    })?;

    let manifest = AudioManifest::from_toml(&manifest_text)?;
    if !manifest.is_compatible_with(expected_opm_version)? {
        return Err(format!(
            "Archive audio manifest compatible_opm '{}' does not match OPM {expected_opm_version}",
            manifest.compatible_opm
        ));
    }

    let checksums = parse_checksums_map(&checksums_text);
    let mut verified_audio_files = 0usize;

    for asset in &manifest.assets {
        let Some((actual_size, actual_sha)) = audio_entries.get(&asset.path) else {
            return Err(format!(
                "Release archive is missing audio asset: {}",
                asset.path
            ));
        };
        if *actual_size != asset.size {
            return Err(format!(
                "Archive size mismatch for {}: expected {}, got {}",
                asset.path, asset.size, actual_size
            ));
        }
        if !actual_sha.eq_ignore_ascii_case(&asset.sha256) {
            return Err(format!(
                "Archive SHA-256 mismatch for {}: expected {}, got {}",
                asset.path, asset.sha256, actual_sha
            ));
        }
        match checksums.get(&asset.path) {
            Some(c) if c.eq_ignore_ascii_case(&asset.sha256) => {}
            _ => {
                return Err(format!(
                    "Archive checksums.sha256 mismatch or missing entry for {}",
                    asset.path
                ));
            }
        }
        verified_audio_files += 1;
    }

    Ok(UnifiedArchiveReport {
        binary_path,
        binary_size,
        audio_manifest: manifest,
        verified_audio_files,
        has_readme,
        has_license,
    })
}

/// Extract and verify `share/opm/audio/` from a unified release archive into `dest_audio_dir`.
///
/// Uses a temporary staging directory and atomic swap with backup so failed upgrades
/// never destroy a previously working audio installation.
pub fn install_audio_from_archive(
    archive_path: &Path,
    dest_audio_dir: &Path,
    opm_version: &str,
) -> Result<usize, String> {
    let parent = dest_audio_dir
        .parent()
        .ok_or_else(|| "Invalid audio installation directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "Cannot create audio parent directory {}: {e}",
            parent.display()
        )
    })?;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stage = parent.join(format!(".opm-audio-stage-{}-{nonce}", std::process::id()));
    let backup = parent.join(format!(".opm-audio-backup-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&stage).map_err(|e| format!("Cannot create audio staging dir: {e}"))?;

    let result = (|| -> Result<usize, String> {
        let file = File::open(archive_path)
            .map_err(|e| format!("Cannot open archive {}: {e}", archive_path.display()))?;
        let decoder = GzDecoder::new(file);
        let mut archive = Archive::new(decoder);
        let prefix = format!("{ARCHIVE_AUDIO_PREFIX}/");
        let mut extracted_count = 0usize;

        for entry in archive
            .entries()
            .map_err(|e| format!("Invalid archive: {e}"))?
        {
            let mut entry = entry.map_err(|e| format!("Corrupt archive entry: {e}"))?;
            let path = entry
                .path()
                .map_err(|e| format!("Invalid entry path: {e}"))?
                .into_owned();
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(format!("Unsafe archive path: {}", path.display()));
            }
            let posix = path_to_posix(&path);
            let Some(rel) = posix.strip_prefix(&prefix) else {
                continue;
            };
            if rel.is_empty() {
                continue;
            }
            let entry_type = entry.header().entry_type();
            if entry_type == EntryType::Directory {
                fs::create_dir_all(stage.join(rel))
                    .map_err(|e| format!("Cannot create audio subdirectory: {e}"))?;
                continue;
            }
            if entry_type != EntryType::Regular {
                return Err(format!("Refusing non-regular audio archive entry: {posix}"));
            }
            let out_path = stage.join(rel);
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p).map_err(|e| format!("Cannot create audio directory: {e}"))?;
            }
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out_path)
                .map_err(|e| format!("Cannot write staged audio file {rel}: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Cannot extract audio file {rel}: {e}"))?;
            out.sync_all()
                .map_err(|e| format!("Cannot sync audio file {rel}: {e}"))?;
            extracted_count += 1;
        }

        if extracted_count == 0 {
            return Err("Archive contains no packaged audio resources".into());
        }

        let report = verify_audio_directory(&stage, opm_version);
        if !report.is_ok() {
            let summary = report
                .issues
                .iter()
                .map(AudioIssue::description)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!("Staged audio verification failed: {summary}"));
        }

        let had_existing = dest_audio_dir.exists();
        if had_existing {
            fs::rename(dest_audio_dir, &backup)
                .map_err(|e| format!("Cannot back up existing audio dir: {e}"))?;
        }
        if let Err(e) = fs::rename(&stage, dest_audio_dir) {
            if had_existing {
                let _ = fs::rename(&backup, dest_audio_dir);
            }
            return Err(format!("Cannot activate new audio directory: {e}"));
        }
        if had_existing {
            let _ = fs::remove_dir_all(&backup);
        }

        Ok(report.ok_assets)
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }

    result
}

/// Resolve the default destination directory for installed audio assets relative to `exe_path`.
pub fn default_audio_install_dir(exe_path: &Path, data_dir: &Path) -> PathBuf {
    if let Some(parent) = exe_path.parent() {
        if parent.file_name().and_then(|n| n.to_str()) == Some("bin") {
            if let Some(prefix) = parent.parent() {
                return prefix.join("share/opm/audio");
            }
        }
        return parent.join("share/opm/audio");
    }
    data_dir.join("audio")
}

fn parse_checksums_map(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((hash, path)) = trimmed.split_once("  ") {
            map.insert(path.trim().to_string(), hash.trim().to_ascii_lowercase());
        } else {
            let mut parts = trimmed.split_whitespace();
            if let (Some(hash), Some(path)) = (parts.next(), parts.next()) {
                map.insert(
                    path.trim_start_matches('*').to_string(),
                    hash.to_ascii_lowercase(),
                );
            }
        }
    }
    map
}

fn hash_reader<R: Read>(reader: &mut R) -> Result<(u64, String), String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, format!("{:x}", hasher.finalize())))
}

fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_safe_rel_str(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if path.trim().is_empty()
        || p.is_absolute()
        || p.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("Unsafe audio asset path: {path}"));
    }
    Ok(())
}

fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_archive::build_package_archive;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "opm-audio-assets-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_audio_tree(dir: &Path) {
        fs::create_dir_all(dir.join("TUI")).unwrap();
        fs::create_dir_all(dir.join("originals")).unwrap();
        fs::write(dir.join("completion-chime.mp3"), b"fake-mp3-completion").unwrap();
        fs::write(dir.join("progress-tick.mp3"), b"fake-mp3-tick").unwrap();
        fs::write(dir.join("TUI/option-select.mp3"), b"fake-mp3-select").unwrap();
        // Excluded files:
        fs::write(dir.join("originals/old.mp3"), b"must-exclude").unwrap();
        fs::write(dir.join("TUI/Audio"), b"\n").unwrap();
        fs::write(dir.join("Audio.md"), b"doc").unwrap();
        fs::write(dir.join("scratch.tmp"), b"tmp").unwrap();
    }

    #[test]
    fn collects_and_excludes_originals_placeholders_and_temp_files() {
        let root = temp_dir("collect");
        seed_audio_tree(&root);

        let files = collect_audio_assets(&root).unwrap();
        let names: Vec<String> = files.iter().map(|p| path_to_posix(p)).collect();
        assert_eq!(
            names,
            vec![
                "TUI/option-select.mp3",
                "completion-chime.mp3",
                "progress-tick.mp3",
            ]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stages_verifies_and_detects_missing_or_corrupted_assets() {
        let root = temp_dir("verify");
        let src = root.join("src");
        let staged = root.join("staged");
        seed_audio_tree(&src);

        let manifest = stage_audio_assets(&src, &staged, "0.1.12", ">=0.1.12, <1.0.0").unwrap();
        assert_eq!(manifest.assets.len(), 3);
        assert!(!staged.join("originals").exists());
        assert!(!staged.join("TUI/Audio").exists());

        let ok = verify_audio_directory(&staged, "0.1.12");
        assert!(ok.is_ok(), "issues: {:?}", ok.issues);
        assert_eq!(ok.ok_assets, 3);

        // Incompatible OPM version
        let bad_ver = verify_audio_directory(&staged, "2.0.0");
        assert!(
            bad_ver
                .issues
                .iter()
                .any(|i| matches!(i, AudioIssue::IncompatibleOpmVersion { .. }))
        );

        // Corrupt asset
        fs::write(staged.join("completion-chime.mp3"), b"CORRUPTED-DATA-HERE").unwrap();
        let corrupt = verify_audio_directory(&staged, "0.1.12");
        assert!(
            corrupt
                .issues
                .iter()
                .any(|i| matches!(i, AudioIssue::ChecksumMismatch { .. }))
        );

        // Missing asset
        fs::remove_file(staged.join("TUI/option-select.mp3")).unwrap();
        let missing = verify_audio_directory(&staged, "0.1.12");
        assert!(
            missing
                .issues
                .iter()
                .any(|i| matches!(i, AudioIssue::MissingAsset(_)))
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolves_audio_directory_priority_and_warns_on_invalid_overrides() {
        let root = temp_dir("resolve");
        let env_dir = root.join("env");
        let cfg_dir = root.join("cfg");
        let prefix_dir = root.join("prefix");
        let shared = prefix_dir.join("share/opm/audio");
        let exe = prefix_dir.join("bin/opm");
        let data = root.join("data");
        let xdg = data.join("audio");
        let cwd = root.join("cwd");
        let dev = cwd.join("assets/audio");

        for d in [&env_dir, &cfg_dir, &shared, &xdg, &dev] {
            fs::create_dir_all(d).unwrap();
        }

        // 1. Env override wins
        let r = resolve_audio_directory(
            env_dir.to_str(),
            cfg_dir.to_str(),
            Some(&exe),
            &data,
            Some(&cwd),
        );
        assert_eq!(r.source, Some(AudioSourceKind::EnvOverride));
        assert!(r.warnings.is_empty());

        // 2. Invalid env override warns and falls back to config override
        let r = resolve_audio_directory(
            Some("/nonexistent/opm-audio-dir"),
            cfg_dir.to_str(),
            Some(&exe),
            &data,
            Some(&cwd),
        );
        assert_eq!(r.source, Some(AudioSourceKind::ConfigOverride));
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("OPM_AUDIO_DIR"));

        // 3. Installed shared beats XDG and dev fallback
        let r = resolve_audio_directory(None, None, Some(&exe), &data, Some(&cwd));
        assert_eq!(r.source, Some(AudioSourceKind::InstalledShared));

        // 4. XDG beats dev fallback
        fs::remove_dir_all(&shared).unwrap();
        let r = resolve_audio_directory(None, None, Some(&exe), &data, Some(&cwd));
        assert_eq!(r.source, Some(AudioSourceKind::XdgData));

        // 5. Dev fallback works when installed/XDG missing
        fs::remove_dir_all(&xdg).unwrap();
        let r = resolve_audio_directory(None, None, Some(&exe), &data, Some(&cwd));
        assert_eq!(r.source, Some(AudioSourceKind::SourceTreeFallback));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn builds_verifies_and_installs_unified_archive_deterministically() {
        let root = temp_dir("unified");
        let audio_src = root.join("audio-src");
        let payload = root.join("payload");
        let dist1 = root.join("dist1");
        let dist2 = root.join("dist2");
        let install_audio = root.join("installed/share/opm/audio");
        seed_audio_tree(&audio_src);

        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::write(payload.join("bin/opm"), b"fake-opm-binary").unwrap();
        stage_audio_assets(
            &audio_src,
            &payload.join(ARCHIVE_AUDIO_PREFIX),
            "0.1.12",
            ">=0.1.12, <1.0.0",
        )
        .unwrap();

        let a1 =
            build_package_archive(&payload, &dist1, "opm", "0.1.12", "android", "aarch64").unwrap();
        let a2 =
            build_package_archive(&payload, &dist2, "opm", "0.1.12", "android", "aarch64").unwrap();
        assert_eq!(a1.sha256, a2.sha256, "archive build must be deterministic");

        let report = verify_unified_archive(&a1.archive_path, "0.1.12").unwrap();
        assert_eq!(report.binary_path, "bin/opm");
        assert_eq!(report.verified_audio_files, 3);

        // Fresh install of audio assets from unified archive
        let count = install_audio_from_archive(&a1.archive_path, &install_audio, "0.1.12").unwrap();
        assert_eq!(count, 3);
        assert!(verify_audio_directory(&install_audio, "0.1.12").is_ok());

        // Upgrade over existing audio install succeeds cleanly
        let count2 =
            install_audio_from_archive(&a1.archive_path, &install_audio, "0.1.12").unwrap();
        assert_eq!(count2, 3);
        assert!(verify_audio_directory(&install_audio, "0.1.12").is_ok());

        let _ = fs::remove_dir_all(root);
    }
}
