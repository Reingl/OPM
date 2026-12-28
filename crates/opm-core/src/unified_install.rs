//! Unified installation paths sharing `package_manager`'s transactional DB,
//! receipt-before-commit, backup, and rollback primitives.
//!
//! Supports:
//! - Local verified `.tar.gz` package archives (`install_local_archive`)
//! - Official OPM binary repository index packages (`install_from_repository`)
//! - Verified prebuilt GitHub release binaries (`install_github_prebuilt`)

use crate::dependency::DependencyResolver;
use crate::download::{DownloadStage, download_file_with_stage};
use crate::error::ErrorCode;
use crate::package_archive::extract_package_archive;
use crate::package_manager::{
    InstallFailure, InstallOptions, InstallProgress, WorkDirGuard, current_timestamp_string,
    installation_rollback_failure, load_installed_map, open_database, receipts_dir,
    restore_backups, safe_relative_path, state_dir,
};
use crate::providers::github::{
    GitHubReleaseProvider, GitHubUpdateSource, download_release_asset_with_stage,
};
use crate::receipts::{
    InstallReason, OwnedFile, OwnedFileType, PackageReceipt, ReceiptDependencies, ReceiptOwnership,
    ReceiptPackage, ReceiptPlatform, ReceiptRelease, ReceiptSource, ReceiptStore, sha256_file,
};
use crate::repository::{ResolvedIndexPackage, resolve_install_plan_from_indexes};
use crate::self_update::{find_checksum_asset, resolve_expected_sha256};
use opm_config::RepositorySourceConfig;
use rusqlite::{OptionalExtension, params};
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Parameters describing a verified archive ready to install transactionally.
struct PreparedInstall<'a> {
    name: &'a str,
    version: &'a str,
    provider: &'a str,
    source_ref: &'a str,
    asset_name: &'a str,
    archive_sha256: &'a str,
    archive_path: &'a Path,
    runtime_deps: &'a BTreeMap<String, String>,
    build_deps: &'a BTreeMap<String, String>,
    optional_deps: &'a BTreeMap<String, String>,
    strip_manifest: bool,
}

fn commit_archive_install<F>(
    root: &Path,
    options: &InstallOptions,
    spec: PreparedInstall<'_>,
    mut progress: F,
) -> Result<(), InstallFailure>
where
    F: FnMut(InstallProgress),
{
    if root == Path::new("/") || root == Path::new("/data/data/com.termux/files/usr") {
        return Err(InstallFailure {
            message: "Refusing to use a system or Termux prefix as the install root".into(),
            code: ErrorCode::PermissionDenied,
            critical: false,
            recovery: None,
        });
    }

    let db = open_database(root)?;

    let existing_version: Option<String> = db
        .connection()
        .query_row(
            "SELECT version FROM packages WHERE name = ?1",
            [spec.name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let is_upgrade = if let Some(installed_ver) = existing_version {
        if !options.upgrade {
            return Err(InstallFailure {
                message: format!(
                    "{} {installed_ver} is already installed. Use --upgrade to upgrade or remove it first.",
                    spec.name
                ),
                code: ErrorCode::DuplicatePackage,
                critical: false,
                recovery: Some(ErrorCode::DuplicatePackage.info().recovery_hint.into()),
            });
        }
        if let (Ok(old_v), Ok(new_v)) =
            (Version::parse(&installed_ver), Version::parse(spec.version))
        {
            if new_v == old_v {
                return Err(InstallFailure {
                    message: format!(
                        "{} {} is already installed and up to date.",
                        spec.name, spec.version
                    ),
                    code: ErrorCode::DuplicatePackage,
                    critical: false,
                    recovery: None,
                });
            }
            if new_v < old_v {
                return Err(InstallFailure {
                    message: format!(
                        "Refusing to downgrade {} from {installed_ver} to {}.",
                        spec.name, spec.version
                    ),
                    code: ErrorCode::DuplicatePackage,
                    critical: false,
                    recovery: None,
                });
            }
        }
        true
    } else {
        false
    };

    let state = state_dir(root);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let work = state.join(format!("install-{}-{nonce}", std::process::id()));
    let _work_guard = WorkDirGuard::new(work.clone());
    let staging = work.join("staging");
    let backup_dir = work.join("backup");
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    progress(InstallProgress::Extracting);
    let extracted = extract_package_archive(spec.archive_path, &staging)
        .map_err(|e| format!("Package extraction failed: {e}"))?;

    let files: Vec<OwnedFile> = extracted
        .into_iter()
        .filter(|entry| {
            matches!(entry.file_type, OwnedFileType::File)
                && (!spec.strip_manifest || entry.path != "opm.toml")
        })
        .collect();

    if files.is_empty() {
        return Err("Package archive contains no installable files".into());
    }

    progress(InstallProgress::Extracted { files: files.len() });

    let existing_owned: BTreeSet<String> = if is_upgrade {
        let mut stmt = db
            .connection()
            .prepare("SELECT path FROM owned_files WHERE package_name = ?1")
            .map_err(|e| e.to_string())?;
        let set = stmt
            .query_map([spec.name], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(|e| e.to_string())?;
        set
    } else {
        BTreeSet::new()
    };

    let mut planned = Vec::new();
    for entry in &files {
        let relative = safe_relative_path(&entry.path)?;
        let source = staging.join(&relative);
        let destination = root.join(&relative);
        let rel_str = relative.to_string_lossy().to_string();

        if (destination.exists() || fs::symlink_metadata(&destination).is_ok())
            && !existing_owned.contains(&rel_str)
        {
            return Err(format!(
                "Installation conflict: {} already exists",
                relative.display()
            )
            .into());
        }

        planned.push((relative, source, destination, entry.sha256.clone()));
    }

    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    if is_upgrade && !existing_owned.is_empty() {
        fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
        for old_rel in &existing_owned {
            let rel = safe_relative_path(old_rel)?;
            let current_path = root.join(&rel);
            if current_path.is_file() {
                let bkp_path = backup_dir.join(&rel);
                if let Some(parent) = bkp_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                if let Err(err) = fs::rename(&current_path, &bkp_path) {
                    let _ = restore_backups(&backups);
                    return Err(format!("Cannot back up {}: {err}", current_path.display()).into());
                }
                backups.push((bkp_path, current_path));
            }
        }
    }

    let mut moved = Vec::new();
    for (index, (relative, source, destination, _)) in planned.iter().enumerate() {
        progress(InstallProgress::Installing {
            current: index + 1,
            total: planned.len(),
        });
        if let Some(parent) = destination.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                return Err(installation_rollback_failure(
                    "Cannot create package directory",
                    &err.to_string(),
                    &moved,
                    &backups,
                ));
            }
        }
        if let Err(err) = fs::rename(source, destination) {
            return Err(installation_rollback_failure(
                &format!("Cannot install {}", relative.display()),
                &err.to_string(),
                &moved,
                &backups,
            ));
        }
        moved.push(destination.clone());
    }

    // Write atomic TOML receipt BEFORE committing SQLite transaction.
    let receipt = PackageReceipt {
        format_version: 1,
        package: ReceiptPackage {
            name: spec.name.to_string(),
            version: spec.version.to_string(),
            installed_at: current_timestamp_string(),
            install_reason: InstallReason::Explicit,
        },
        source: ReceiptSource {
            provider: spec.provider.to_string(),
            repository: spec.source_ref.to_string(),
            reference: Some(format!("v{}", spec.version)),
        },
        release: Some(ReceiptRelease {
            asset: spec.asset_name.to_string(),
            sha256: spec.archive_sha256.to_string(),
        }),
        source_build: None,
        platform: ReceiptPlatform {
            os: crate::host_os().to_string(),
            architecture: crate::host_architecture().to_string(),
        },
        ownership: ReceiptOwnership {
            files: planned
                .iter()
                .map(|(rel, _, _, hash)| OwnedFile {
                    path: rel.to_string_lossy().to_string(),
                    sha256: hash.clone(),
                    file_type: OwnedFileType::File,
                })
                .collect(),
        },
        dependencies: ReceiptDependencies {
            runtime: spec.runtime_deps.keys().cloned().collect(),
            build: spec.build_deps.keys().cloned().collect(),
            optional: spec.optional_deps.keys().cloned().collect(),
        },
    };

    let receipt_path = receipts_dir(root).join(format!("{}.toml", spec.name));
    let receipt_backup = receipt_path
        .exists()
        .then(|| fs::read(&receipt_path).ok())
        .flatten();
    let restore_receipt = |had: &Option<Vec<u8>>| {
        if let Some(prev) = had {
            let _ = fs::write(&receipt_path, prev);
        } else {
            let _ = fs::remove_file(&receipt_path);
        }
    };

    if let Err(err) = ReceiptStore::new(receipts_dir(root)).write(&receipt) {
        return Err(installation_rollback_failure(
            "Could not write integrity receipt",
            &err,
            &moved,
            &backups,
        ));
    }

    progress(InstallProgress::Recording);
    let conn = db.connection();
    if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE;") {
        restore_receipt(&receipt_backup);
        return Err(installation_rollback_failure(
            "Could not begin database transaction",
            &e.to_string(),
            &moved,
            &backups,
        ));
    }

    let db_result = (|| -> Result<(), String> {
        if is_upgrade {
            conn.execute("DELETE FROM packages WHERE name = ?1", [spec.name])
                .map_err(|e| e.to_string())?;
        }
        conn.execute(
            "INSERT INTO packages (name, version, source, source_reference, release_asset, sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                spec.name,
                spec.version,
                spec.provider,
                spec.source_ref,
                spec.asset_name,
                spec.archive_sha256
            ],
        )
        .map_err(|e| e.to_string())?;

        for (kind, map) in [
            ("runtime", spec.runtime_deps),
            ("build", spec.build_deps),
            ("optional", spec.optional_deps),
        ] {
            for (dep_name, req) in map {
                conn.execute(
                    "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![spec.name, dep_name, req, kind],
                )
                .map_err(|e| e.to_string())?;
            }
        }

        for (relative, _, _, _) in &planned {
            conn.execute(
                "INSERT INTO owned_files (path, package_name, file_type)
                 VALUES (?1, ?2, 'file')",
                params![relative.to_string_lossy(), spec.name],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    })();

    if let Err(err) = db_result {
        let _ = conn.execute_batch("ROLLBACK;");
        restore_receipt(&receipt_backup);
        return Err(installation_rollback_failure(
            "Could not record installation",
            &err,
            &moved,
            &backups,
        ));
    }

    if let Err(err) = conn.execute_batch("COMMIT;") {
        let _ = conn.execute_batch("ROLLBACK;");
        restore_receipt(&receipt_backup);
        return Err(installation_rollback_failure(
            "Could not commit installation transaction",
            &err.to_string(),
            &moved,
            &backups,
        ));
    }

    progress(InstallProgress::Completed {
        name: spec.name.to_string(),
        version: spec.version.to_string(),
        files: planned.len(),
    });
    Ok(())
}

/// Install a local `.tar.gz` package archive containing an `opm.toml` manifest
/// (or paired with an external `manifest_path`).
pub fn install_local_archive<F>(
    archive_path: &Path,
    manifest_path: Option<&Path>,
    expected_sha256: Option<&str>,
    root: &Path,
    options: &InstallOptions,
    progress: F,
) -> Result<(), InstallFailure>
where
    F: FnMut(InstallProgress),
{
    if !archive_path.is_file() {
        return Err(InstallFailure {
            message: format!("Local archive not found: {}", archive_path.display()),
            code: ErrorCode::PackageNotFound,
            critical: false,
            recovery: None,
        });
    }

    let actual_sha = sha256_file(archive_path)?;
    if let Some(expected) = expected_sha256 {
        if !actual_sha.eq_ignore_ascii_case(expected.trim()) {
            return Err(InstallFailure {
                message: format!(
                    "Local archive SHA-256 mismatch: expected {}, got {actual_sha}",
                    expected.trim()
                ),
                code: ErrorCode::ChecksumMismatch,
                critical: false,
                recovery: None,
            });
        }
    }

    let manifest_text = if let Some(mpath) = manifest_path {
        fs::read_to_string(mpath)
            .map_err(|e| format!("Cannot read manifest {}: {e}", mpath.display()))?
    } else {
        read_manifest_from_archive(archive_path)?
    };

    let manifest = crate::parse_manifest(&manifest_text).map_err(|e| InstallFailure {
        message: format!("Invalid package manifest: {e}"),
        code: ErrorCode::InvalidManifest,
        critical: false,
        recovery: None,
    })?;
    manifest.validate().map_err(|e| InstallFailure {
        message: e,
        code: ErrorCode::InvalidManifest,
        critical: false,
        recovery: None,
    })?;
    if !manifest.supports_host() {
        return Err(InstallFailure {
            message: format!(
                "Package {} {} does not support {}-{}",
                manifest.package.name,
                manifest.package.version,
                crate::host_os(),
                crate::host_architecture()
            ),
            code: ErrorCode::UnsupportedArchitecture,
            critical: false,
            recovery: None,
        });
    }

    let db = open_database(root)?;
    let installed_map = load_installed_map(&db)?;
    let dep_res = DependencyResolver::resolve(&manifest, &installed_map, false)?;
    if !dep_res.is_complete() {
        let missing: Vec<String> = dep_res
            .missing
            .iter()
            .map(|d| format!("missing {} ({})", d.name, d.required_version))
            .chain(
                dep_res
                    .incompatible
                    .iter()
                    .map(|d| format!("incompatible {} ({})", d.name, d.required_version)),
            )
            .collect();
        return Err(InstallFailure {
            message: format!("Unresolved dependencies: {}", missing.join(", ")),
            code: ErrorCode::DependencyConflict,
            critical: false,
            recovery: None,
        });
    }

    let mut runtime_deps: BTreeMap<String, String> = manifest.dependencies.legacy.clone();
    for (k, v) in &manifest.dependencies.runtime {
        runtime_deps.insert(k.clone(), v.clone());
    }
    let asset_name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("local.tar.gz");
    let source_ref = archive_path.display().to_string();

    commit_archive_install(
        root,
        options,
        PreparedInstall {
            name: &manifest.package.name,
            version: &manifest.package.version,
            provider: "local",
            source_ref: &source_ref,
            asset_name,
            archive_sha256: &actual_sha,
            archive_path,
            runtime_deps: &runtime_deps,
            build_deps: &manifest.dependencies.build,
            optional_deps: &manifest.dependencies.optional,
            strip_manifest: manifest_path.is_none(),
        },
        progress,
    )
}

/// Resolve and install a package and its transitive runtime dependencies from configured
/// cached `opm-index.toml` repositories in topological order, falling back across artifact
/// mirrors and verifying SHA-256 checksums.
pub fn install_from_repository<F>(
    package_name: &str,
    version_req: Option<&VersionReq>,
    root: &Path,
    data_dir: &Path,
    sources: &[RepositorySourceConfig],
    options: &InstallOptions,
    mut progress: F,
) -> Result<ResolvedIndexPackage, InstallFailure>
where
    F: FnMut(InstallProgress),
{
    progress(InstallProgress::ResolvingRelease);
    let db = open_database(root)?;
    let installed_map = load_installed_map(&db)?;
    let installed_versions: BTreeMap<String, semver::Version> = installed_map
        .iter()
        .map(|(k, v)| (k.clone(), v.version.clone()))
        .collect();
    drop(db);

    let plan = resolve_install_plan_from_indexes(
        data_dir,
        sources,
        package_name,
        version_req,
        &installed_versions,
        crate::host_os(),
        crate::host_architecture(),
        Some(env!("CARGO_PKG_VERSION")),
    )
    .map_err(|e| {
        let code = if e.contains("Circular dependency") || e.contains("Dependency conflict") {
            ErrorCode::DependencyConflict
        } else {
            ErrorCode::PackageNotFound
        };
        InstallFailure {
            message: e,
            code,
            critical: false,
            recovery: None,
        }
    })?;

    let mut target_resolved: Option<ResolvedIndexPackage> = None;
    let total_steps = plan.len();
    for (idx, step) in plan.into_iter().enumerate() {
        let step_opts = if step.explicit {
            options.clone()
        } else {
            InstallOptions { upgrade: false }
        };
        let is_target = step.explicit && idx + 1 == total_steps;
        let dep_name = step.resolved.package.name.clone();
        let installed = install_single_resolved_artifact(
            step.resolved,
            root,
            &step_opts,
            &mut progress,
        )
        .map_err(|mut err| {
            if !step.explicit {
                err.message = format!(
                    "Failed installing transitive dependency '{dep_name}' for '{package_name}': {}",
                    err.message
                );
            }
            err
        })?;
        if is_target || target_resolved.is_none() {
            target_resolved = Some(installed);
        }
    }

    target_resolved.ok_or_else(|| InstallFailure {
        message: format!("Empty install plan for package '{package_name}'"),
        code: ErrorCode::PackageNotFound,
        critical: false,
        recovery: None,
    })
}

fn install_single_resolved_artifact<F>(
    resolved: ResolvedIndexPackage,
    root: &Path,
    options: &InstallOptions,
    progress: &mut F,
) -> Result<ResolvedIndexPackage, InstallFailure>
where
    F: FnMut(InstallProgress),
{
    let package_name = resolved.package.name.as_str();
    let state = state_dir(root);
    fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let dl_dir = state.join(format!("install-dl-{}-{nonce}", std::process::id()));
    let _guard = WorkDirGuard::new(dl_dir.clone());
    fs::create_dir_all(&dl_dir).map_err(|e| e.to_string())?;
    let archive_path = dl_dir.join(&resolved.artifact.filename);

    let mut candidate_urls = vec![resolved.artifact.url.as_str()];
    for mirror in &resolved.artifact.mirrors {
        candidate_urls.push(mirror.as_str());
    }

    let mut downloaded_ok = false;
    let mut last_err = String::new();
    let cell = std::cell::RefCell::new(&mut *progress);
    for url in candidate_urls {
        let _ = fs::remove_file(&archive_path);
        match download_file_with_stage(
            url,
            &archive_path,
            &resolved.artifact.sha256,
            |cur, tot| {
                (cell.borrow_mut())(InstallProgress::Downloading {
                    current: cur,
                    total: tot,
                })
            },
            |stage| match stage {
                DownloadStage::Verifying => (cell.borrow_mut())(InstallProgress::Verifying),
            },
        ) {
            Ok(_) => {
                downloaded_ok = true;
                break;
            }
            Err(e) => last_err = format!("{url}: {e}"),
        }
    }
    if !downloaded_ok {
        return Err(InstallFailure {
            message: format!("Failed to download verified artifact for {package_name}: {last_err}"),
            code: if last_err.contains("SHA-256 mismatch") {
                ErrorCode::ChecksumMismatch
            } else {
                ErrorCode::NetworkUnavailable
            },
            critical: false,
            recovery: None,
        });
    }

    commit_archive_install(
        root,
        options,
        PreparedInstall {
            name: &resolved.package.name,
            version: &resolved.version.version,
            provider: &resolved.repo_name,
            source_ref: &resolved.repo_name,
            asset_name: &resolved.artifact.filename,
            archive_sha256: &resolved.artifact.sha256,
            archive_path: &archive_path,
            runtime_deps: &resolved.version.runtime_dependencies,
            build_deps: &resolved.version.build_dependencies,
            optional_deps: &resolved.version.optional_dependencies,
            strip_manifest: true,
        },
        &mut *progress,
    )?;

    Ok(resolved)
}

/// Install a verified prebuilt GitHub release archive for a non-OPM repository.
/// Refuses unverified artifacts (requires SHA-256 from provider digest or `.sha256` asset).
pub fn install_github_prebuilt<F>(
    repository: &str,
    root: &Path,
    options: &InstallOptions,
    mut progress: F,
) -> Result<(), InstallFailure>
where
    F: FnMut(InstallProgress),
{
    let (owner, repo) = repository
        .split_once('/')
        .ok_or_else(|| InstallFailure::from("Repository must be OWNER/REPOSITORY"))?;
    let pkg_name = repo.to_ascii_lowercase();

    progress(InstallProgress::ResolvingRelease);
    let provider = GitHubReleaseProvider::new()?;
    let release = provider
        .fetch_latest_detailed(owner, repo)?
        .ok_or_else(|| InstallFailure {
            message: format!("{repository} has no published GitHub release"),
            code: ErrorCode::PackageNotFound,
            critical: false,
            recovery: None,
        })?;

    let version_str = release
        .release
        .version
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let os = crate::host_os();
    let arch = crate::host_architecture();
    let asset = select_prebuilt_asset(&release.assets, os, arch)
        .map_err(|e| InstallFailure {
            message: format!("Ambiguous release assets for {repository}: {e}"),
            code: ErrorCode::SecurityRisk,
            critical: false,
            recovery: None,
        })?
        .ok_or_else(|| InstallFailure {
            message: format!(
                "No compatible {os}-{arch} archive release asset found for {repository}"
            ),
            code: ErrorCode::UnsupportedArchitecture,
            critical: false,
            recovery: None,
        })?;

    progress(InstallProgress::FetchingChecksum);
    let checksum_asset =
        find_checksum_asset(&release.assets, &asset.name).map_err(|e| InstallFailure {
            message: format!("Ambiguous checksum metadata for '{}': {e}", asset.name),
            code: ErrorCode::SecurityRisk,
            critical: false,
            recovery: None,
        })?;
    let source = GitHubUpdateSource::new(owner, repo)?;
    let expected_sha =
        resolve_expected_sha256(&source, asset, checksum_asset.as_ref()).map_err(|e| {
            InstallFailure {
                message: format!(
                    "Refusing unverified prebuilt release asset '{}': {e}",
                    asset.name
                ),
                code: ErrorCode::SecurityRisk,
                critical: false,
                recovery: None,
            }
        })?;

    let state = state_dir(root);
    fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let dl_dir = state.join(format!("install-pre-{}-{nonce}", std::process::id()));
    let _guard = WorkDirGuard::new(dl_dir.clone());
    fs::create_dir_all(&dl_dir).map_err(|e| e.to_string())?;
    let archive_path = dl_dir.join(&asset.name);

    let cell = std::cell::RefCell::new(&mut progress);
    download_release_asset_with_stage(
        &asset.download_url,
        &archive_path,
        &expected_sha,
        |cur, tot| {
            (cell.borrow_mut())(InstallProgress::Downloading {
                current: cur,
                total: tot,
            })
        },
        |stage| match stage {
            DownloadStage::Verifying => (cell.borrow_mut())(InstallProgress::Verifying),
        },
    )?;

    let empty = BTreeMap::new();
    commit_archive_install(
        root,
        options,
        PreparedInstall {
            name: &pkg_name,
            version: &version_str,
            provider: "github-prebuilt",
            source_ref: repository,
            asset_name: &asset.name,
            archive_sha256: &expected_sha,
            archive_path: &archive_path,
            runtime_deps: &empty,
            build_deps: &empty,
            optional_deps: &empty,
            strip_manifest: true,
        },
        progress,
    )
}

/// Select a unique compatible `.tar.gz`/`.tgz` prebuilt asset for `(os, arch)`.
/// Ignores checksum/metadata files, handles common architecture aliases (`arm64`, `amd64`),
/// and refuses ambiguous multiple matches instead of guessing.
pub fn select_prebuilt_asset<'a>(
    assets: &'a [crate::audit::UpstreamReleaseAsset],
    os: &str,
    arch: &str,
) -> Result<Option<&'a crate::audit::UpstreamReleaseAsset>, String> {
    let matches_arch = |lower: &str| match arch {
        "aarch64" => lower.contains("aarch64") || lower.contains("arm64"),
        "x86_64" => lower.contains("x86_64") || lower.contains("amd64"),
        other => lower.contains(other),
    };
    let is_archive = |lower: &str| lower.ends_with(".tar.gz") || lower.ends_with(".tgz");
    let is_meta = |lower: &str| {
        lower.ends_with(".sha256")
            || lower.ends_with(".sha512")
            || lower.ends_with(".sig")
            || lower.ends_with(".asc")
    };

    let candidates: Vec<&crate::audit::UpstreamReleaseAsset> = assets
        .iter()
        .filter(|a| {
            let l = a.name.to_ascii_lowercase();
            is_archive(&l) && !is_meta(&l) && l.contains(os) && matches_arch(&l)
        })
        .collect();

    if candidates.len() > 1 {
        let names: Vec<&str> = candidates.iter().map(|a| a.name.as_str()).collect();
        return Err(format!(
            "found multiple matching archives for {os}-{arch} ({}). Refusing to guess.",
            names.join(", ")
        ));
    }

    Ok(candidates.into_iter().next())
}

fn read_manifest_from_archive(archive_path: &Path) -> Result<String, String> {
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tar::Archive;

    let file = fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?;
        let normalized = path.strip_prefix(".").unwrap_or(&path);
        if normalized == Path::new("opm.toml") {
            let mut text = String::new();
            entry
                .take(256 * 1024)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            return Ok(text);
        }
    }
    Err("Local archive is missing opm.toml (pass --manifest <file> to supply one)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_archive::build_package_archive;
    use crate::package_manager::{
        list_installed_records, remove_package_with_progress, verify_installed,
    };

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d =
            std::env::temp_dir().join(format!("opm-uinst-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn installs_upgrades_verifies_and_removes_local_archive() {
        let root = temp_dir("local");
        let install_root = root.join("root");
        let payload1 = root.join("p1");
        let payload2 = root.join("p2");
        let dist = root.join("dist");

        for (dir, ver, body) in [(&payload1, "1.0.0", b"v1"), (&payload2, "1.1.0", b"v2")] {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin/demo"), body).unwrap();
            fs::write(
                dir.join("opm.toml"),
                format!("format_version = 1\n[package]\nname = \"demo\"\nversion = \"{ver}\"\nlicense = \"MIT\"\n"),
            )
            .unwrap();
        }

        let a1 = build_package_archive(
            &payload1,
            &dist,
            "demo",
            "1.0.0",
            crate::host_os(),
            crate::host_architecture(),
        )
        .unwrap();
        let a2 = build_package_archive(
            &payload2,
            &dist,
            "demo",
            "1.1.0",
            crate::host_os(),
            crate::host_architecture(),
        )
        .unwrap();

        install_local_archive(
            &a1.archive_path,
            None,
            Some(&a1.sha256),
            &install_root,
            &InstallOptions::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(
            list_installed_records(&install_root).unwrap()[0].version,
            "1.0.0"
        );
        assert!(verify_installed("demo", &install_root).unwrap().is_ok());

        // Upgrade
        install_local_archive(
            &a2.archive_path,
            None,
            Some(&a2.sha256),
            &install_root,
            &InstallOptions { upgrade: true },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            list_installed_records(&install_root).unwrap()[0].version,
            "1.1.0"
        );
        assert_eq!(fs::read(install_root.join("bin/demo")).unwrap(), b"v2");
        assert!(verify_installed("demo", &install_root).unwrap().is_ok());

        // Bad checksum rejected
        assert!(
            install_local_archive(
                &a2.archive_path,
                None,
                Some(&"0".repeat(64)),
                &install_root,
                &InstallOptions { upgrade: true },
                |_| {}
            )
            .is_err()
        );

        // Clean removal
        remove_package_with_progress("demo", &install_root, |_| {}).unwrap();
        assert!(list_installed_records(&install_root).unwrap().is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn select_prebuilt_asset_handles_aliases_and_rejects_ambiguity() {
        use crate::audit::UpstreamReleaseAsset;
        let mk = |name: &str| UpstreamReleaseAsset {
            name: name.into(),
            download_url: format!("https://github.com/example/app/releases/download/v1/{name}"),
            content_type: None,
            size: 100,
            digest: None,
        };

        let assets = vec![
            mk("app-1.0-android-arm64.tgz"),
            mk("app-1.0-android-arm64.tgz.sha256"),
            mk("app-1.0-linux-amd64.tar.gz"),
            mk("app-1.0-linux-arm64.tar.gz"),
        ];
        assert_eq!(
            select_prebuilt_asset(&assets, "android", "aarch64")
                .unwrap()
                .unwrap()
                .name,
            "app-1.0-android-arm64.tgz"
        );
        assert_eq!(
            select_prebuilt_asset(&assets, "linux", "x86_64")
                .unwrap()
                .unwrap()
                .name,
            "app-1.0-linux-amd64.tar.gz"
        );
        assert!(
            select_prebuilt_asset(&assets, "macos", "aarch64")
                .unwrap()
                .is_none()
        );

        let ambiguous = vec![
            mk("app-1.0-linux-x86_64.tar.gz"),
            mk("app-1.0-linux-amd64-musl.tar.gz"),
        ];
        assert!(select_prebuilt_asset(&ambiguous, "linux", "x86_64").is_err());
    }
}
