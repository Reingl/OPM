//! Complete runtime asset management extending `audio_assets`.
//!
//! Manages categorized runtime resources (audio, templates, configuration examples,
//! and extensible future categories) inside unified OPM release archives, including
//! manifest generation, SHA-256 verification, atomic staging/swap with backup & rollback,
//! and optional per-category updates.

use crate::audio_assets::{
    ARCHIVE_AUDIO_PREFIX, AUDIO_CHECKSUMS_FILENAME, AUDIO_MANIFEST_FILENAME, stage_audio_assets,
    verify_audio_directory,
};
use crate::receipts::sha256_file;
use flate2::read::GzDecoder;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use tar::{Archive, EntryType};

pub const RUNTIME_MANIFEST_FORMAT_VERSION: u32 = 1;
pub const RUNTIME_MANIFEST_FILENAME: &str = "assets-manifest.toml";
pub const RUNTIME_CHECKSUMS_FILENAME: &str = "assets.sha256";
pub const ARCHIVE_SHARE_PREFIX: &str = "share/opm";
/// Maximum archive entries scanned when extracting runtime assets.
pub const MAX_RUNTIME_ENTRIES: usize = 10_000;
/// Maximum total decompressed bytes extracted for runtime assets (512 MiB).
pub const MAX_RUNTIME_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;

/// Unified runtime assets manifest stored at `share/opm/assets-manifest.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeAssetsManifest {
    pub format_version: u32,
    pub asset_version: String,
    pub compatible_opm: String,
    pub categories: Vec<String>,
    pub assets: Vec<RuntimeAssetEntry>,
}

/// Metadata entry for a single packaged runtime resource.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeAssetEntry {
    pub category: String,
    pub filename: String,
    /// Relative path inside `share/opm/` (POSIX separators).
    pub path: String,
    /// Target installation subpath relative to prefix (`share/opm/...`).
    pub install_dest: String,
    pub size: u64,
    pub sha256: String,
    pub required: bool,
}

impl RuntimeAssetsManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != RUNTIME_MANIFEST_FORMAT_VERSION {
            return Err(format!(
                "Unsupported runtime assets manifest format version: {}",
                self.format_version
            ));
        }
        Version::parse(&self.asset_version)
            .map_err(|_| format!("Invalid runtime asset_version: {}", self.asset_version))?;
        VersionReq::parse(&self.compatible_opm).map_err(|_| {
            format!(
                "Invalid runtime compatible_opm requirement: {}",
                self.compatible_opm
            )
        })?;
        let mut seen = BTreeSet::new();
        for asset in &self.assets {
            validate_rel(&asset.path)?;
            validate_rel(&asset.install_dest)?;
            if asset.category.trim().is_empty() || asset.filename.trim().is_empty() {
                return Err("Runtime asset category and filename cannot be empty".into());
            }
            if asset.sha256.len() != 64 || !asset.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("Invalid SHA-256 for runtime asset {}", asset.path));
            }
            if !seen.insert(&asset.path) {
                return Err(format!("Duplicate runtime asset path: {}", asset.path));
            }
        }
        Ok(())
    }

    pub fn is_compatible_with(&self, opm_version: &str) -> Result<bool, String> {
        let req = VersionReq::parse(&self.compatible_opm).map_err(|e| e.to_string())?;
        let ver = Version::parse(opm_version).map_err(|e| e.to_string())?;
        Ok(req.matches(&ver))
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        let m: Self = toml::from_str(content).map_err(|e| e.to_string())?;
        m.validate()?;
        Ok(m)
    }
}

/// Summary of verifying an installed `share/opm/` runtime assets directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAssetsReport {
    pub directory: PathBuf,
    pub manifest_version: Option<String>,
    pub checked: usize,
    pub ok: usize,
    pub issues: Vec<String>,
}

impl RuntimeAssetsReport {
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Stage all runtime asset categories (audio, templates, config examples, runtime resources)
/// into `payload_dir/share/opm/` and generate the unified manifest & checksums.
pub fn stage_runtime_assets(
    project_root: &Path,
    payload_dir: &Path,
    version: &str,
    compatible_opm: &str,
    include_audio: bool,
) -> Result<RuntimeAssetsManifest, String> {
    let share_dir = payload_dir.join(ARCHIVE_SHARE_PREFIX);
    fs::create_dir_all(&share_dir)
        .map_err(|e| format!("Cannot create runtime share directory: {e}"))?;

    let mut categories = Vec::new();
    let mut assets = Vec::new();

    // 1. Audio assets (delegates to audio_assets to preserve manifest.toml + checksums.sha256).
    if include_audio {
        let audio_src = project_root.join("assets").join("audio");
        if !audio_src.is_dir() {
            return Err(format!(
                "Required audio asset directory not found: {}",
                audio_src.display()
            ));
        }
        let audio_dst = payload_dir.join(ARCHIVE_AUDIO_PREFIX);
        let audio_manifest = stage_audio_assets(&audio_src, &audio_dst, version, compatible_opm)?;
        categories.push("audio".into());

        for a in &audio_manifest.assets {
            let rel = format!("audio/{}", a.path);
            assets.push(RuntimeAssetEntry {
                category: "audio".into(),
                filename: a.filename.clone(),
                path: rel.clone(),
                install_dest: format!("{ARCHIVE_SHARE_PREFIX}/{rel}"),
                size: a.size,
                sha256: a.sha256.clone(),
                required: a.required,
            });
        }
        for meta_file in [AUDIO_MANIFEST_FILENAME, AUDIO_CHECKSUMS_FILENAME] {
            let full = audio_dst.join(meta_file);
            let rel = format!("audio/{meta_file}");
            assets.push(RuntimeAssetEntry {
                category: "audio".into(),
                filename: meta_file.into(),
                path: rel.clone(),
                install_dest: format!("{ARCHIVE_SHARE_PREFIX}/{rel}"),
                size: fs::metadata(&full).map_err(|e| e.to_string())?.len(),
                sha256: sha256_file(&full)?,
                required: true,
            });
        }
    }

    // 2. Configuration example resource (if present).
    let config_example = project_root.join("config.example.toml");
    if config_example.is_file() {
        let rel = "config/config.example.toml".to_string();
        let dst = share_dir.join(&rel);
        fs::create_dir_all(dst.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::copy(&config_example, &dst)
            .map_err(|e| format!("Cannot stage config.example.toml: {e}"))?;
        categories.push("config".into());
        assets.push(RuntimeAssetEntry {
            category: "config".into(),
            filename: "config.example.toml".into(),
            path: rel.clone(),
            install_dest: format!("{ARCHIVE_SHARE_PREFIX}/{rel}"),
            size: fs::metadata(&dst).map_err(|e| e.to_string())?.len(),
            sha256: sha256_file(&dst)?,
            required: false,
        });
    }

    // 3. Optional templates & runtime resource directories.
    for (category, candidates) in [
        ("templates", &["assets/templates", "templates"][..]),
        ("runtime", &["assets/runtime"][..]),
    ] {
        if let Some(src_dir) = candidates
            .iter()
            .map(|c| project_root.join(c))
            .find(|p| p.is_dir())
        {
            let mut files = Vec::new();
            collect_regular_files(&src_dir, &src_dir, &mut files)?;
            if !files.is_empty() {
                categories.push(category.into());
                for rel_file in files {
                    let posix = path_to_posix(&rel_file);
                    let src = src_dir.join(&rel_file);
                    let rel = format!("{category}/{posix}");
                    let dst = share_dir.join(&rel);
                    if let Some(p) = dst.parent() {
                        fs::create_dir_all(p).map_err(|e| e.to_string())?;
                    }
                    fs::copy(&src, &dst).map_err(|e| format!("Cannot stage {rel}: {e}"))?;
                    assets.push(RuntimeAssetEntry {
                        category: category.into(),
                        filename: rel_file
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or_default()
                            .to_string(),
                        path: rel.clone(),
                        install_dest: format!("{ARCHIVE_SHARE_PREFIX}/{rel}"),
                        size: fs::metadata(&dst).map_err(|e| e.to_string())?.len(),
                        sha256: sha256_file(&dst)?,
                        required: true,
                    });
                }
            }
        }
    }

    assets.sort_by(|a, b| a.path.cmp(&b.path));
    let mut checksums = String::new();
    for asset in &assets {
        checksums.push_str(&format!("{}  {}\n", asset.sha256, asset.path));
    }

    let manifest = RuntimeAssetsManifest {
        format_version: RUNTIME_MANIFEST_FORMAT_VERSION,
        asset_version: version.to_string(),
        compatible_opm: compatible_opm.to_string(),
        categories,
        assets,
    };
    let manifest_toml = manifest.to_toml()?;
    fs::write(share_dir.join(RUNTIME_MANIFEST_FILENAME), manifest_toml)
        .map_err(|e| format!("Cannot write {RUNTIME_MANIFEST_FILENAME}: {e}"))?;
    fs::write(share_dir.join(RUNTIME_CHECKSUMS_FILENAME), checksums)
        .map_err(|e| format!("Cannot write {RUNTIME_CHECKSUMS_FILENAME}: {e}"))?;

    Ok(manifest)
}

/// Verify all assets listed in `share/opm/assets-manifest.toml`.
pub fn verify_runtime_assets(share_opm_dir: &Path, opm_version: &str) -> RuntimeAssetsReport {
    let manifest_path = share_opm_dir.join(RUNTIME_MANIFEST_FILENAME);
    let content = match fs::read_to_string(&manifest_path) {
        Ok(c) => c,
        Err(e) => {
            return RuntimeAssetsReport {
                directory: share_opm_dir.to_path_buf(),
                manifest_version: None,
                checked: 0,
                ok: 0,
                issues: vec![format!("Cannot read {RUNTIME_MANIFEST_FILENAME}: {e}")],
            };
        }
    };

    let manifest = match RuntimeAssetsManifest::from_toml(&content) {
        Ok(m) => m,
        Err(e) => {
            return RuntimeAssetsReport {
                directory: share_opm_dir.to_path_buf(),
                manifest_version: None,
                checked: 0,
                ok: 0,
                issues: vec![format!("Invalid {RUNTIME_MANIFEST_FILENAME}: {e}")],
            };
        }
    };

    let mut issues = Vec::new();
    match manifest.is_compatible_with(opm_version) {
        Ok(true) => {}
        Ok(false) => issues.push(format!(
            "Runtime assets require OPM {}, installed OPM is {opm_version}",
            manifest.compatible_opm
        )),
        Err(e) => issues.push(e),
    }

    let mut checked = 0usize;
    let mut ok = 0usize;
    for asset in &manifest.assets {
        checked += 1;
        let full = share_opm_dir.join(&asset.path);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                if meta.len() != asset.size {
                    issues.push(format!(
                        "Size mismatch for {}: expected {}, got {}",
                        asset.path,
                        asset.size,
                        meta.len()
                    ));
                    continue;
                }
                match sha256_file(&full) {
                    Ok(actual) if actual.eq_ignore_ascii_case(&asset.sha256) => ok += 1,
                    Ok(actual) => issues.push(format!(
                        "SHA-256 mismatch for {}: expected {}, got {actual}",
                        asset.path, asset.sha256
                    )),
                    Err(e) => issues.push(format!("Cannot hash {}: {e}", asset.path)),
                }
            }
            Ok(_) => issues.push(format!(
                "Non-regular file for runtime asset: {}",
                asset.path
            )),
            Err(_) => issues.push(format!("Missing runtime asset: {}", asset.path)),
        }
    }

    // Cross-check audio directory if present
    let audio_dir = share_opm_dir.join("audio");
    if audio_dir.is_dir() {
        let audio_report = verify_audio_directory(&audio_dir, opm_version);
        for issue in audio_report.issues {
            let msg = format!("audio: {}", issue.description());
            if !issues.contains(&msg) {
                issues.push(msg);
            }
        }
    }

    RuntimeAssetsReport {
        directory: share_opm_dir.to_path_buf(),
        manifest_version: Some(manifest.asset_version),
        checked,
        ok,
        issues,
    }
}

/// Active swapped runtime assets transaction that restores previous assets
/// automatically on `rollback()` or `Drop` unless `commit()` is called.
pub struct RuntimeAssetsTransaction {
    pub dest_share_dir: PathBuf,
    pub extracted_count: usize,
    backup_dir: PathBuf,
    swapped_items: Vec<PathBuf>,
    backed_up_items: Vec<PathBuf>,
    committed: bool,
    rolled_back: bool,
}

impl RuntimeAssetsTransaction {
    /// Finalize the transaction and delete the backup of previous assets.
    pub fn commit(mut self) -> usize {
        self.committed = true;
        if self.backup_dir.exists() {
            let _ = fs::remove_dir_all(&self.backup_dir);
        }
        self.extracted_count
    }

    /// Restore every backed-up item and remove newly placed items.
    /// Returns any errors encountered while restoring; preserves `backup_dir` if restore fails.
    pub fn rollback(&mut self) -> Result<(), String> {
        if self.committed || self.rolled_back {
            return Ok(());
        }
        self.rolled_back = true;
        let errors = rollback_swaps(
            &self.dest_share_dir,
            &self.swapped_items,
            &self.backup_dir,
            &self.backed_up_items,
        );
        if errors.is_empty() {
            if self.backup_dir.exists() {
                let _ = fs::remove_dir_all(&self.backup_dir);
            }
            Ok(())
        } else {
            Err(format!(
                "Runtime asset rollback incomplete (backup preserved at {}): {}",
                self.backup_dir.display(),
                errors.join("; ")
            ))
        }
    }
}

impl Drop for RuntimeAssetsTransaction {
    fn drop(&mut self) {
        if !self.committed && !self.rolled_back {
            let _ = self.rollback();
        }
    }
}

/// Extract, verify, and swap runtime assets (`share/opm/`) from a unified archive while
/// retaining a recoverable backup until the caller invokes `commit()`.
pub fn begin_runtime_assets_transaction(
    archive_path: &Path,
    dest_share_dir: &Path,
    opm_version: &str,
) -> Result<RuntimeAssetsTransaction, String> {
    begin_runtime_assets_transaction_with_limits(
        archive_path,
        dest_share_dir,
        opm_version,
        None,
        MAX_RUNTIME_ENTRIES,
        MAX_RUNTIME_EXPANDED_BYTES,
    )
}

pub(crate) fn begin_runtime_assets_transaction_with_limits(
    archive_path: &Path,
    dest_share_dir: &Path,
    opm_version: &str,
    only_category: Option<&str>,
    max_entries: usize,
    max_expanded_bytes: u64,
) -> Result<RuntimeAssetsTransaction, String> {
    let parent = dest_share_dir
        .parent()
        .ok_or_else(|| "Invalid runtime asset destination".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("Cannot create share parent dir: {e}"))?;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stage = parent.join(format!(".opm-runtime-stage-{}-{nonce}", std::process::id()));
    let backup = parent.join(format!(
        ".opm-runtime-backup-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&stage).map_err(|e| format!("Cannot create runtime staging dir: {e}"))?;

    let prefix = format!("{ARCHIVE_SHARE_PREFIX}/");
    let extract_result = (|| -> Result<usize, String> {
        let file = File::open(archive_path).map_err(|e| format!("Cannot open archive: {e}"))?;
        let decoder = GzDecoder::new(file);
        let mut archive = Archive::new(decoder);
        let mut extracted = 0usize;
        let mut scanned = 0usize;
        let mut expanded_bytes = 0u64;

        for entry in archive
            .entries()
            .map_err(|e| format!("Invalid archive: {e}"))?
        {
            scanned += 1;
            if scanned > max_entries {
                return Err(format!(
                    "Runtime asset archive exceeds maximum entry count ({max_entries})"
                ));
            }
            let mut entry = entry.map_err(|e| format!("Corrupt entry: {e}"))?;
            let raw_path = entry.path().map_err(|e| e.to_string())?.into_owned();
            let path = raw_path
                .strip_prefix(".")
                .unwrap_or(&raw_path)
                .to_path_buf();
            if path.as_os_str().is_empty() {
                if entry.header().entry_type() == EntryType::Directory {
                    continue;
                }
                return Err(format!("Unsafe path in archive: {}", raw_path.display()));
            }
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(format!("Unsafe path in archive: {}", raw_path.display()));
            }
            let posix = path_to_posix(&path);
            let Some(rel) = posix.strip_prefix(&prefix) else {
                continue;
            };
            if rel.is_empty() {
                continue;
            }
            if let Some(cat) = only_category {
                let is_cat = rel == cat || rel.starts_with(&format!("{cat}/"));
                if !is_cat {
                    continue;
                }
            }
            let et = entry.header().entry_type();
            if et == EntryType::Directory {
                fs::create_dir_all(stage.join(rel)).map_err(|e| e.to_string())?;
                continue;
            }
            if et != EntryType::Regular {
                return Err(format!("Unsupported runtime asset entry type: {posix}"));
            }
            let out_path = stage.join(rel);
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out_path)
                .map_err(|e| format!("Cannot write staged asset {rel}: {e}"))?;
            let remaining = max_expanded_bytes.saturating_sub(expanded_bytes);
            let mut limited = (&mut entry).take(remaining.saturating_add(1));
            let copied = std::io::copy(&mut limited, &mut out).map_err(|e| e.to_string())?;
            expanded_bytes = expanded_bytes.saturating_add(copied);
            if expanded_bytes > max_expanded_bytes {
                return Err(format!(
                    "Runtime assets exceed maximum decompressed size limit ({max_expanded_bytes} bytes)"
                ));
            }
            out.sync_all().map_err(|e| e.to_string())?;
            extracted += 1;
        }

        if extracted == 0 {
            return Err("Archive contains no matching runtime assets".into());
        }

        if only_category.is_none() {
            if stage.join(RUNTIME_MANIFEST_FILENAME).is_file() {
                let report = verify_runtime_assets(&stage, opm_version);
                if !report.is_ok() {
                    return Err(format!(
                        "Staged runtime assets verification failed: {}",
                        report.issues.join("; ")
                    ));
                }
            } else if stage.join("audio").is_dir() {
                let report = verify_audio_directory(&stage.join("audio"), opm_version);
                if !report.is_ok() {
                    return Err(format!(
                        "Staged audio assets verification failed: {}",
                        report
                            .issues
                            .iter()
                            .map(|i| i.description())
                            .collect::<Vec<_>>()
                            .join("; ")
                    ));
                }
            }
        } else if let Some(cat) = only_category {
            if cat == "audio" {
                let report = verify_audio_directory(&stage.join("audio"), opm_version);
                if !report.is_ok() {
                    return Err(format!(
                        "Staged audio category verification failed: {}",
                        report
                            .issues
                            .iter()
                            .map(|i| i.description())
                            .collect::<Vec<_>>()
                            .join("; ")
                    ));
                }
            }
        }

        Ok(extracted)
    })();

    let extracted = match extract_result {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };

    // Perform atomic swap into destination, preserving backup until commit().
    let mut swapped_items = Vec::new();
    let mut backed_up_items = Vec::new();
    let items_to_swap: Vec<PathBuf> = if let Some(cat) = only_category {
        vec![PathBuf::from(cat)]
    } else {
        match fs::read_dir(&stage) {
            Ok(rd) => {
                let mut v: Vec<PathBuf> = rd
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().into())
                    .collect();
                v.sort();
                v
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&stage);
                return Err(e.to_string());
            }
        }
    };

    if let Err(e) = fs::create_dir_all(dest_share_dir).and_then(|_| fs::create_dir_all(&backup)) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("Cannot prepare runtime asset directories: {e}"));
    }

    for name in &items_to_swap {
        let src = stage.join(name);
        let dst = dest_share_dir.join(name);
        let bkp = backup.join(name);
        if dst.exists() || fs::symlink_metadata(&dst).is_ok() {
            if let Err(e) = fs::rename(&dst, &bkp) {
                let rb_errs =
                    rollback_swaps(dest_share_dir, &swapped_items, &backup, &backed_up_items);
                let _ = fs::remove_dir_all(&stage);
                if rb_errs.is_empty() {
                    let _ = fs::remove_dir_all(&backup);
                }
                return Err(format!("Cannot back up existing runtime asset: {e}"));
            }
            backed_up_items.push(name.clone());
        }
        if let Err(e) = fs::rename(&src, &dst) {
            let rb_errs = rollback_swaps(dest_share_dir, &swapped_items, &backup, &backed_up_items);
            let _ = fs::remove_dir_all(&stage);
            if rb_errs.is_empty() {
                let _ = fs::remove_dir_all(&backup);
            }
            return Err(format!("Cannot activate runtime asset: {e}"));
        }
        swapped_items.push(name.clone());
    }

    let _ = fs::remove_dir_all(&stage);

    Ok(RuntimeAssetsTransaction {
        dest_share_dir: dest_share_dir.to_path_buf(),
        extracted_count: extracted,
        backup_dir: backup,
        swapped_items,
        backed_up_items,
        committed: false,
        rolled_back: false,
    })
}

/// Atomically install or upgrade all runtime assets (`share/opm/`) from a unified archive,
/// or optionally a single category (e.g. `Some("audio")`) for independent asset updates.
pub fn install_runtime_assets_from_archive(
    archive_path: &Path,
    dest_share_dir: &Path,
    opm_version: &str,
    only_category: Option<&str>,
) -> Result<usize, String> {
    let tx = begin_runtime_assets_transaction_with_limits(
        archive_path,
        dest_share_dir,
        opm_version,
        only_category,
        MAX_RUNTIME_ENTRIES,
        MAX_RUNTIME_EXPANDED_BYTES,
    )?;
    Ok(tx.commit())
}

fn rollback_swaps(
    dest: &Path,
    swapped: &[PathBuf],
    backup: &Path,
    backed_up: &[PathBuf],
) -> Vec<String> {
    let mut errors = Vec::new();
    for name in swapped.iter().rev() {
        let p = dest.join(name);
        let res = if p.is_dir() && !p.is_symlink() {
            fs::remove_dir_all(&p)
        } else if p.exists() || fs::symlink_metadata(&p).is_ok() {
            fs::remove_file(&p)
        } else {
            Ok(())
        };
        if let Err(e) = res {
            errors.push(format!("remove {}: {e}", p.display()));
        }
    }
    for name in backed_up.iter().rev() {
        let src = backup.join(name);
        let dst = dest.join(name);
        if src.exists() || fs::symlink_metadata(&src).is_ok() {
            if let Err(e) = fs::rename(&src, &dst) {
                errors.push(format!("restore {}: {e}", dst.display()));
            }
        }
    }
    errors
}

/// Resolve the default `share/opm` install directory relative to `exe_path`.
pub fn default_share_install_dir(exe_path: &Path, data_dir: &Path) -> PathBuf {
    if let Some(parent) = exe_path.parent() {
        if parent.file_name().and_then(|n| n.to_str()) == Some("bin") {
            if let Some(prefix) = parent.parent() {
                return prefix.join("share/opm");
            }
        }
        return parent.join("share/opm");
    }
    data_dir.to_path_buf()
}

fn collect_regular_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_regular_files(root, &p, out)?;
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|_| "escaped root".to_string())?;
            if rel
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && !n.ends_with(".tmp"))
            {
                out.push(rel.to_path_buf());
            }
        }
    }
    Ok(())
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

fn validate_rel(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if path.trim().is_empty()
        || p.is_absolute()
        || p.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("Unsafe runtime asset path: {path}"));
    }
    Ok(())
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
            "opm-runtime-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn stages_verifies_and_updates_runtime_assets_and_single_category() {
        let root = temp_dir("full");
        let project = root.join("project");
        let payload = root.join("payload");
        let dist = root.join("dist");
        let install_share = root.join("installed/share/opm");

        fs::create_dir_all(project.join("assets/audio/TUI")).unwrap();
        fs::create_dir_all(project.join("assets/templates")).unwrap();
        fs::write(project.join("assets/audio/confirm.mp3"), b"mp3-confirm").unwrap();
        fs::write(
            project.join("assets/audio/TUI/option-select.mp3"),
            b"mp3-select",
        )
        .unwrap();
        fs::write(project.join("config.example.toml"), b"format_version = 1\n").unwrap();
        fs::write(
            project.join("assets/templates/opm.toml"),
            b"format_version = 1\n",
        )
        .unwrap();

        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::write(payload.join("bin/opm"), b"bin").unwrap();

        let manifest =
            stage_runtime_assets(&project, &payload, "0.1.12", ">=0.1.12, <1.0.0", true).unwrap();
        assert!(manifest.categories.contains(&"audio".to_string()));
        assert!(manifest.categories.contains(&"config".to_string()));
        assert!(manifest.categories.contains(&"templates".to_string()));

        let archive =
            build_package_archive(&payload, &dist, "opm", "0.1.12", "android", "aarch64").unwrap();
        let count = install_runtime_assets_from_archive(
            &archive.archive_path,
            &install_share,
            "0.1.12",
            None,
        )
        .unwrap();
        assert!(count >= 4);

        let report = verify_runtime_assets(&install_share, "0.1.12");
        assert!(report.is_ok(), "issues: {:?}", report.issues);

        // Corrupt audio and verify detection + independent audio category update
        fs::write(install_share.join("audio/confirm.mp3"), b"corrupted").unwrap();
        assert!(!verify_runtime_assets(&install_share, "0.1.12").is_ok());

        let updated = install_runtime_assets_from_archive(
            &archive.archive_path,
            &install_share,
            "0.1.12",
            Some("audio"),
        )
        .unwrap();
        assert!(updated >= 2);
        assert!(verify_runtime_assets(&install_share, "0.1.12").is_ok());

        // Decompressed-size limit rejects oversized archives before touching destination.
        let err = begin_runtime_assets_transaction_with_limits(
            &archive.archive_path,
            &install_share,
            "0.1.12",
            None,
            MAX_RUNTIME_ENTRIES,
            8,
        )
        .err()
        .unwrap();
        assert!(err.contains("decompressed size limit"));

        // Rollback restores previous assets after swap if caller does not commit.
        let proj2 = root.join("project2");
        let pay2 = root.join("payload2");
        fs::create_dir_all(proj2.join("assets/audio")).unwrap();
        fs::write(proj2.join("assets/audio/confirm.mp3"), b"mp3-confirm-v2").unwrap();
        fs::create_dir_all(pay2.join("bin")).unwrap();
        fs::write(pay2.join("bin/opm"), b"bin").unwrap();
        stage_runtime_assets(&proj2, &pay2, "0.1.13", ">=0.1.12, <1.0.0", true).unwrap();
        let archive2 =
            build_package_archive(&pay2, &dist, "opm", "0.1.13", "android", "aarch64").unwrap();
        let mut tx =
            begin_runtime_assets_transaction(&archive2.archive_path, &install_share, "0.1.13")
                .unwrap();
        assert_eq!(
            fs::read(install_share.join("audio/confirm.mp3")).unwrap(),
            b"mp3-confirm-v2"
        );
        tx.rollback().unwrap();
        assert_eq!(
            fs::read(install_share.join("audio/confirm.mp3")).unwrap(),
            b"mp3-confirm"
        );

        let _ = fs::remove_dir_all(root);
    }
}
