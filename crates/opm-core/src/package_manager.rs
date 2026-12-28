use crate::audit::DetailedRelease;
use crate::dependency::{DependencyResolver, InstalledPackage, find_cleanup_candidates};
use crate::error::ErrorCode;
use crate::installed::InstalledDatabase;
use crate::providers::github::{GitHubReleaseProvider, download_release_asset_with_stage};
use crate::receipts::{
    InstallReason, OwnedFile, OwnedFileType, PackageReceipt, ReceiptDependencies, ReceiptOwnership,
    ReceiptPackage, ReceiptPlatform, ReceiptRelease, ReceiptSource, ReceiptStore, sha256_file,
};
use crate::self_update::{find_checksum_asset, parse_checksum_file};
use rusqlite::{OptionalExtension, params};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    pub message: String,
    pub code: ErrorCode,
    pub critical: bool,
    pub recovery: Option<String>,
}

impl InstallFailure {
    fn ordinary(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: ErrorCode::OperationFailed,
            critical: false,
            recovery: None,
        }
    }

    fn with_code(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code,
            critical: false,
            recovery: Some(code.info().recovery_hint.to_string()),
        }
    }

    fn critical(message: impl Into<String>, recovery: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: ErrorCode::CriticalInstallFailure,
            critical: true,
            recovery: Some(recovery.into()),
        }
    }
}

impl std::fmt::Display for InstallFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl From<String> for InstallFailure {
    fn from(message: String) -> Self {
        Self::ordinary(message)
    }
}

impl From<&str> for InstallFailure {
    fn from(message: &str) -> Self {
        Self::ordinary(message)
    }
}

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub upgrade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackageRecord {
    pub name: String,
    pub version: String,
    pub source: String,
    pub source_reference: Option<String>,
    pub release_asset: Option<String>,
    pub sha256: Option<String>,
    pub installed_at: String,
    pub explicitly_installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfoSummary {
    pub record: InstalledPackageRecord,
    pub owned_files: Vec<String>,
    pub dependencies: Vec<(String, String, String)>,
    pub required_by: Vec<String>,
    pub receipt_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageVerifyReport {
    pub name: String,
    pub version: String,
    pub checked_files: usize,
    pub ok_files: usize,
    pub missing_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub symlink_violations: Vec<String>,
    pub receipt_present: bool,
}

impl PackageVerifyReport {
    pub fn is_ok(&self) -> bool {
        self.missing_files.is_empty()
            && self.modified_files.is_empty()
            && self.symlink_violations.is_empty()
    }
}

fn rollback_installed_files(paths: &[PathBuf]) -> Vec<String> {
    let mut failures = Vec::new();

    for path in paths.iter().rev() {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                failures.push(format!("{} ({error})", path.display()));
            }
        }
    }

    failures
}

pub(crate) fn restore_backups(backups: &[(PathBuf, PathBuf)]) -> Vec<String> {
    let mut failures = Vec::new();
    for (backup_path, original_path) in backups.iter().rev() {
        if let Some(parent) = original_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(error) = fs::rename(backup_path, original_path) {
            failures.push(format!(
                "{} -> {} ({error})",
                backup_path.display(),
                original_path.display()
            ));
        }
    }
    failures
}

pub(crate) fn installation_rollback_failure(
    operation: &str,
    cause: &str,
    paths: &[PathBuf],
    backups: &[(PathBuf, PathBuf)],
) -> InstallFailure {
    let mut failures = rollback_installed_files(paths);
    failures.extend(restore_backups(backups));

    if failures.is_empty() {
        InstallFailure::ordinary(format!("{operation}: {cause}"))
    } else {
        InstallFailure::critical(
            format!("{operation}: {cause}. Automatic rollback was incomplete."),
            format!(
                "Files could not be fully restored. Inspect these paths manually:\n{}",
                failures.join("\n")
            ),
        )
    }
}

#[derive(Debug, Clone)]
pub enum InstallProgress {
    ResolvingRelease,
    FetchingManifest,
    FetchingChecksum,
    Downloading {
        current: u64,
        total: Option<u64>,
    },
    Verifying,
    Extracting,
    Extracted {
        files: usize,
    },
    Installing {
        current: usize,
        total: usize,
    },
    Recording,
    Completed {
        name: String,
        version: String,
        files: usize,
    },
}

#[derive(Debug, Clone)]
pub enum UninstallProgress {
    Inspecting {
        name: String,
    },
    RemovingFile {
        current: usize,
        total: usize,
        path: String,
    },
    CleaningDirectories,
    Recording,
    Completed {
        name: String,
        version: String,
        removed: usize,
        missing: usize,
        directories: usize,
    },
}

#[derive(Debug, Clone)]
pub struct UninstallSummary {
    pub name: String,
    pub version: String,
    pub removed: usize,
    pub missing: usize,
    pub directories: usize,
    pub cleanup_candidates: Vec<String>,
}

pub(crate) fn state_dir(root: &Path) -> PathBuf {
    root.join(".opm-state")
}

pub(crate) fn receipts_dir(root: &Path) -> PathBuf {
    state_dir(root).join("receipts")
}

pub(crate) fn open_database(root: &Path) -> Result<InstalledDatabase, String> {
    fs::create_dir_all(root).map_err(|e| format!("Cannot create install root: {e}"))?;
    if fs::symlink_metadata(root)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Install root cannot be a symbolic link".into());
    }

    let state = state_dir(root);
    fs::create_dir_all(&state).map_err(|e| format!("Cannot create OPM state directory: {e}"))?;

    let db = InstalledDatabase::open(state.join("installed.sqlite3"))
        .map_err(|e| format!("Cannot open installed-package database: {e}"))?;

    // Ensure indexes exist cleanly on older databases.
    db.connection()
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_owned_files_package ON owned_files(package_name);",
        )
        .map_err(|e| format!("Cannot initialize package database indexes: {e}"))?;

    Ok(db)
}

pub(crate) fn load_installed_map(
    db: &InstalledDatabase,
) -> Result<BTreeMap<String, InstalledPackage>, String> {
    let conn = db.connection();
    let mut map = BTreeMap::new();

    let mut stmt = conn
        .prepare(
            "SELECT name, version, explicitly_installed, protected, externally_managed FROM packages",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, i64>(4)? != 0,
            ))
        })
        .map_err(|e| e.to_string())?;

    for row in rows {
        let (name, version_str, explicitly_installed, protected, externally_managed) =
            row.map_err(|e| e.to_string())?;
        if let Ok(version) = Version::parse(&version_str) {
            map.insert(
                name.clone(),
                InstalledPackage {
                    name,
                    version,
                    explicitly_installed,
                    protected,
                    externally_managed,
                    required_by: BTreeSet::new(),
                },
            );
        }
    }
    drop(stmt);

    let mut dep_stmt = conn
        .prepare("SELECT owner_package, dependency_name FROM package_dependencies")
        .map_err(|e| e.to_string())?;
    let dep_rows = dep_stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    for row in dep_rows {
        let (owner, dep_name) = row.map_err(|e| e.to_string())?;
        if let Some(pkg) = map.get_mut(&dep_name) {
            pkg.required_by.insert(owner);
        }
    }

    Ok(map)
}

pub(crate) fn safe_relative_path(value: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || value.starts_with(".opm-state/")
        || value == ".opm-state"
    {
        return Err(format!("Unsafe package path: {value}"));
    }
    Ok(path.to_path_buf())
}

fn release_asset<'a>(
    release: &'a DetailedRelease,
    name: &str,
) -> Result<&'a crate::audit::UpstreamReleaseAsset, String> {
    let mut matches = release.assets.iter().filter(|asset| asset.name == name);
    let asset = matches
        .next()
        .ok_or_else(|| format!("Release is missing asset: {name}"))?;
    if matches.next().is_some() {
        return Err(format!("Release contains duplicate asset: {name}"));
    }
    Ok(asset)
}

pub(crate) fn current_timestamp_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("unix:{secs}")
}

/// Guard that cleans up temporary install staging directories on error/drop.
pub(crate) struct WorkDirGuard {
    path: PathBuf,
}

impl WorkDirGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn install_github(repository: &str, root: &Path) -> Result<(), String> {
    install_github_with_progress(repository, root, |_| {})
}

pub fn install_github_with_progress<F>(
    repository: &str,
    root: &Path,
    progress: F,
) -> Result<(), String>
where
    F: FnMut(InstallProgress),
{
    install_github_with_progress_detailed(repository, root, progress)
        .map_err(|error| error.to_string())
}

pub fn install_github_with_progress_detailed<F>(
    repository: &str,
    root: &Path,
    progress: F,
) -> Result<(), InstallFailure>
where
    F: FnMut(InstallProgress),
{
    install_github_with_options(repository, root, &InstallOptions::default(), progress)
}

pub fn install_github_with_options<F>(
    repository: &str,
    root: &Path,
    options: &InstallOptions,
    mut progress: F,
) -> Result<(), InstallFailure>
where
    F: FnMut(InstallProgress),
{
    let mut parts = repository.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return Err("Repository must be OWNER/REPOSITORY".into());
    }

    let root = root.to_path_buf();
    if root == Path::new("/") || root == Path::new("/data/data/com.termux/files/usr") {
        return Err("Refusing to use a system or Termux prefix as the install root".into());
    }

    let db = open_database(&root)?;
    progress(InstallProgress::ResolvingRelease);
    let provider = GitHubReleaseProvider::new().map_err(|e| {
        if e.to_ascii_lowercase().contains("network") || e.to_ascii_lowercase().contains("connect")
        {
            InstallFailure::with_code(ErrorCode::NetworkUnavailable, e)
        } else {
            InstallFailure::ordinary(e)
        }
    })?;
    let release = provider
        .fetch_latest_detailed(owner, repo)
        .map_err(|e| InstallFailure::with_code(ErrorCode::RepositoryUnavailable, e))?
        .ok_or_else(|| {
            InstallFailure::with_code(
                ErrorCode::PackageNotFound,
                "Repository has no published GitHub release",
            )
        })?;

    progress(InstallProgress::FetchingManifest);
    let manifest_asset = release_asset(&release, "opm.toml")
        .map_err(|e| InstallFailure::with_code(ErrorCode::InvalidManifest, e))?;
    let manifest_text = provider.fetch_text_asset(&manifest_asset.download_url, 256 * 1024)?;
    let manifest = crate::parse_manifest(&manifest_text).map_err(|e| {
        InstallFailure::with_code(
            ErrorCode::InvalidManifest,
            format!("Invalid package manifest: {e}"),
        )
    })?;
    manifest
        .validate()
        .map_err(|e| InstallFailure::with_code(ErrorCode::InvalidManifest, e))?;

    if !manifest.supports_host() {
        return Err(InstallFailure::with_code(
            ErrorCode::UnsupportedArchitecture,
            format!(
                "Package {} {} does not support this platform ({}-{})",
                manifest.package.name,
                manifest.package.version,
                crate::host_os(),
                crate::host_architecture()
            ),
        ));
    }

    // Check runtime dependencies against installed packages using DependencyResolver.
    let installed_map = load_installed_map(&db)?;
    let dep_resolution = DependencyResolver::resolve(&manifest, &installed_map, false)
        .map_err(|e| InstallFailure::with_code(ErrorCode::DependencyConflict, e))?;
    if !dep_resolution.is_complete() {
        let mut details = Vec::new();
        for missing in &dep_resolution.missing {
            details.push(format!(
                "missing {} ({})",
                missing.name, missing.required_version
            ));
        }
        for incompat in &dep_resolution.incompatible {
            details.push(format!(
                "incompatible {} (requires {})",
                incompat.name, incompat.required_version
            ));
        }
        return Err(InstallFailure::with_code(
            ErrorCode::DependencyConflict,
            format!("Unresolved dependencies: {}", details.join(", ")),
        ));
    }

    let name = &manifest.package.name;
    let version = &manifest.package.version;

    let existing_version: Option<String> = db
        .connection()
        .query_row(
            "SELECT version FROM packages WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let is_upgrade = if let Some(installed_ver) = existing_version {
        if !options.upgrade {
            return Err(InstallFailure::with_code(
                ErrorCode::DuplicatePackage,
                format!(
                    "{name} {installed_ver} is already installed. Use --upgrade to upgrade or remove it first."
                ),
            ));
        }
        if let (Ok(old_v), Ok(new_v)) = (Version::parse(&installed_ver), Version::parse(version)) {
            if new_v == old_v {
                return Err(InstallFailure::with_code(
                    ErrorCode::DuplicatePackage,
                    format!("{name} {version} is already installed and up to date."),
                ));
            }
            if new_v < old_v {
                return Err(InstallFailure::with_code(
                    ErrorCode::DuplicatePackage,
                    format!(
                        "Refusing to downgrade {name} from {installed_ver} to older version {version}."
                    ),
                ));
            }
        }
        true
    } else {
        false
    };

    let archive_name = format!(
        "{name}-{version}-{}-{}.tar.gz",
        crate::host_os(),
        crate::host_architecture()
    );
    let archive = release_asset(&release, &archive_name)?;
    let checksum_asset = find_checksum_asset(&release.assets, &archive_name)?
        .ok_or_else(|| format!("Release is missing the checksum asset for {archive_name}"))?;

    progress(InstallProgress::FetchingChecksum);
    let checksum_text = provider.fetch_text_asset(&checksum_asset.download_url, 64 * 1024)?;
    let expected_sha256 = parse_checksum_file(&checksum_text, &archive_name)?;

    let state = state_dir(&root);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let work = state.join(format!("install-{}-{nonce}", std::process::id()));
    let _work_guard = WorkDirGuard::new(work.clone());
    let staging = work.join("staging");
    let backup_dir = work.join("backup");
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let archive_path = work.join(&archive_name);
    let progress_cell = std::cell::RefCell::new(&mut progress);
    let download_result = download_release_asset_with_stage(
        &archive.download_url,
        &archive_path,
        &expected_sha256,
        |current, total| {
            (progress_cell.borrow_mut())(InstallProgress::Downloading { current, total });
        },
        |stage| match stage {
            crate::download::DownloadStage::Verifying => {
                (progress_cell.borrow_mut())(InstallProgress::Verifying);
            }
        },
    );

    if let Err(error) = download_result {
        let code = if error.contains("SHA-256 mismatch") {
            ErrorCode::ChecksumMismatch
        } else {
            ErrorCode::NetworkUnavailable
        };
        return Err(InstallFailure::with_code(
            code,
            format!("Verified package download failed: {error}"),
        ));
    }

    progress(InstallProgress::Extracting);
    let extracted = crate::package_archive::extract_package_archive(&archive_path, &staging)
        .map_err(|error| format!("Package extraction failed: {error}"))?;

    let files: Vec<OwnedFile> = extracted
        .into_iter()
        .filter(|entry| matches!(entry.file_type, OwnedFileType::File))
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
        let list = stmt
            .query_map([name], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(|e| e.to_string())?;
        list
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
                if let Err(error) = fs::rename(&current_path, &bkp_path) {
                    let _ = restore_backups(&backups);
                    return Err(format!(
                        "Cannot back up existing file {} during upgrade: {error}",
                        current_path.display()
                    )
                    .into());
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
            if let Err(error) = fs::create_dir_all(parent) {
                return Err(installation_rollback_failure(
                    "Cannot create package directory",
                    &error.to_string(),
                    &moved,
                    &backups,
                ));
            }
        }

        if let Err(error) = fs::rename(source, destination) {
            return Err(installation_rollback_failure(
                &format!("Cannot install {}", relative.display()),
                &error.to_string(),
                &moved,
                &backups,
            ));
        }
        moved.push(destination.clone());
    }

    // Build and write the atomic TOML receipt BEFORE committing the database transaction
    // so a package never silently appears installed without a valid integrity receipt.
    let receipt = PackageReceipt {
        format_version: 1,
        package: ReceiptPackage {
            name: name.to_string(),
            version: version.to_string(),
            installed_at: current_timestamp_string(),
            install_reason: InstallReason::Explicit,
        },
        source: ReceiptSource {
            provider: "github".into(),
            repository: repository.to_string(),
            reference: Some(format!("v{version}")),
        },
        release: Some(ReceiptRelease {
            asset: archive_name.clone(),
            sha256: expected_sha256.clone(),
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
            runtime: manifest
                .dependencies
                .legacy
                .keys()
                .chain(manifest.dependencies.runtime.keys())
                .cloned()
                .collect(),
            build: manifest.dependencies.build.keys().cloned().collect(),
            optional: manifest.dependencies.optional.keys().cloned().collect(),
        },
    };

    let receipt_path = receipts_dir(&root).join(format!("{name}.toml"));
    let receipt_backup = receipt_path
        .exists()
        .then(|| fs::read(&receipt_path).ok())
        .flatten();
    let restore_receipt = |had_backup: &Option<Vec<u8>>| {
        if let Some(previous) = had_backup {
            let _ = fs::write(&receipt_path, previous);
        } else {
            let _ = fs::remove_file(&receipt_path);
        }
    };

    if let Err(error) = ReceiptStore::new(receipts_dir(&root)).write(&receipt) {
        return Err(installation_rollback_failure(
            "Could not write integrity receipt",
            &error,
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

    let database_result = (|| -> Result<(), String> {
        if is_upgrade {
            conn.execute("DELETE FROM packages WHERE name = ?1", [name])
                .map_err(|e| e.to_string())?;
        }

        conn.execute(
            "INSERT INTO packages (name, version, source, source_reference, release_asset, sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                name,
                version,
                "github",
                repository,
                archive_name,
                expected_sha256
            ],
        )
        .map_err(|e| e.to_string())?;

        for (dep_name, req) in manifest
            .dependencies
            .legacy
            .iter()
            .chain(manifest.dependencies.runtime.iter())
        {
            conn.execute(
                "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
                 VALUES (?1, ?2, ?3, 'runtime')",
                params![name, dep_name, req],
            )
            .map_err(|e| e.to_string())?;
        }
        for (dep_name, req) in &manifest.dependencies.build {
            conn.execute(
                "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
                 VALUES (?1, ?2, ?3, 'build')",
                params![name, dep_name, req],
            )
            .map_err(|e| e.to_string())?;
        }
        for (dep_name, req) in &manifest.dependencies.optional {
            conn.execute(
                "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
                 VALUES (?1, ?2, ?3, 'optional')",
                params![name, dep_name, req],
            )
            .map_err(|e| e.to_string())?;
        }

        for (relative, _, _, _) in &planned {
            conn.execute(
                "INSERT INTO owned_files (path, package_name, file_type)
                 VALUES (?1, ?2, 'file')",
                params![relative.to_string_lossy(), name],
            )
            .map_err(|e| e.to_string())?;
        }

        Ok(())
    })();

    if let Err(error) = database_result {
        let _ = conn.execute_batch("ROLLBACK;");
        restore_receipt(&receipt_backup);
        return Err(installation_rollback_failure(
            "Could not record installation",
            &error,
            &moved,
            &backups,
        ));
    }

    if let Err(error) = conn.execute_batch("COMMIT;") {
        let _ = conn.execute_batch("ROLLBACK;");
        restore_receipt(&receipt_backup);
        return Err(installation_rollback_failure(
            "Could not commit installation database transaction",
            &error.to_string(),
            &moved,
            &backups,
        ));
    }

    progress(InstallProgress::Completed {
        name: name.to_string(),
        version: version.to_string(),
        files: planned.len(),
    });

    Ok(())
}

/// Return structured records for all installed packages.
pub fn list_installed_records(root: &Path) -> Result<Vec<InstalledPackageRecord>, String> {
    let db = open_database(root)?;
    let mut statement = db
        .connection()
        .prepare(
            "SELECT name, version, source, source_reference, release_asset, sha256, installed_at, explicitly_installed
             FROM packages ORDER BY name",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok(InstalledPackageRecord {
                name: row.get(0)?,
                version: row.get(1)?,
                source: row.get(2)?,
                source_reference: row.get(3)?,
                release_asset: row.get(4)?,
                sha256: row.get(5)?,
                installed_at: row.get(6)?,
                explicitly_installed: row.get::<_, i64>(7)? != 0,
            })
        })
        .map_err(|e| e.to_string())?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub fn list_installed(root: &Path) -> Result<(), String> {
    let records = list_installed_records(root)?;
    if records.is_empty() {
        println!("No packages installed.");
        return Ok(());
    }
    for record in &records {
        println!(
            "{} {}  [{}]",
            record.name,
            record.version,
            record
                .source_reference
                .as_deref()
                .unwrap_or(record.source.as_str())
        );
    }
    println!("{} package(s) installed.", records.len());
    Ok(())
}

/// Retrieve detailed metadata for an installed package.
pub fn package_info(name: &str, root: &Path) -> Result<PackageInfoSummary, String> {
    let db = open_database(root)?;
    let conn = db.connection();

    let record: InstalledPackageRecord = conn
        .query_row(
            "SELECT name, version, source, source_reference, release_asset, sha256, installed_at, explicitly_installed
             FROM packages WHERE name = ?1",
            [name],
            |row| {
                Ok(InstalledPackageRecord {
                    name: row.get(0)?,
                    version: row.get(1)?,
                    source: row.get(2)?,
                    source_reference: row.get(3)?,
                    release_asset: row.get(4)?,
                    sha256: row.get(5)?,
                    installed_at: row.get(6)?,
                    explicitly_installed: row.get::<_, i64>(7)? != 0,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Package is not installed: {name}"))?;

    let mut f_stmt = conn
        .prepare("SELECT path FROM owned_files WHERE package_name = ?1 ORDER BY path")
        .map_err(|e| e.to_string())?;
    let owned_files = f_stmt
        .query_map([name], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut d_stmt = conn
        .prepare(
            "SELECT dependency_name, required_version, kind
             FROM package_dependencies WHERE owner_package = ?1 ORDER BY dependency_name",
        )
        .map_err(|e| e.to_string())?;
    let dependencies = d_stmt
        .query_map([name], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut r_stmt = conn
        .prepare(
            "SELECT owner_package FROM package_dependencies
             WHERE dependency_name = ?1 ORDER BY owner_package",
        )
        .map_err(|e| e.to_string())?;
    let required_by = r_stmt
        .query_map([name], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let receipt_present = ReceiptStore::new(receipts_dir(root)).read(name).is_ok();

    Ok(PackageInfoSummary {
        record,
        owned_files,
        dependencies,
        required_by,
        receipt_present,
    })
}

/// Verify an installed package's files against its database record and TOML receipt checksums.
pub fn verify_installed(name: &str, root: &Path) -> Result<PackageVerifyReport, String> {
    let info = package_info(name, root)?;
    let receipt = ReceiptStore::new(receipts_dir(root)).read(name).ok();

    let receipt_hashes: BTreeMap<String, String> = receipt
        .as_ref()
        .map(|r| {
            r.ownership
                .files
                .iter()
                .filter_map(|f| f.sha256.as_ref().map(|h| (f.path.clone(), h.clone())))
                .collect()
        })
        .unwrap_or_default();

    let mut checked_files = 0usize;
    let mut ok_files = 0usize;
    let mut missing_files = Vec::new();
    let mut modified_files = Vec::new();
    let mut symlink_violations = Vec::new();

    for rel_str in &info.owned_files {
        checked_files += 1;
        let rel = safe_relative_path(rel_str)?;
        let target = root.join(rel);

        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                symlink_violations.push(rel_str.clone());
            }
            Ok(meta) if meta.file_type().is_file() => {
                if let Some(expected_hash) = receipt_hashes.get(rel_str) {
                    let actual_hash = sha256_file(&target)?;
                    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                        modified_files.push(rel_str.clone());
                        continue;
                    }
                }
                ok_files += 1;
            }
            Ok(_) => {
                modified_files.push(rel_str.clone());
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing_files.push(rel_str.clone());
            }
            Err(err) => return Err(err.to_string()),
        }
    }

    Ok(PackageVerifyReport {
        name: info.record.name,
        version: info.record.version,
        checked_files,
        ok_files,
        missing_files,
        modified_files,
        symlink_violations,
        receipt_present: receipt.is_some(),
    })
}

pub fn remove_package(name: &str, root: &Path) -> Result<(), String> {
    remove_package_with_progress(name, root, |_| {}).map(|summary| {
        println!("Removed {name}.");
        if !summary.cleanup_candidates.is_empty() {
            println!(
                "Unused automatic dependencies: {}",
                summary.cleanup_candidates.join(", ")
            );
        }
    })
}

pub fn remove_package_with_progress<F>(
    name: &str,
    root: &Path,
    mut progress: F,
) -> Result<UninstallSummary, String>
where
    F: FnMut(UninstallProgress),
{
    progress(UninstallProgress::Inspecting {
        name: name.to_string(),
    });

    let db = open_database(root)?;
    let conn = db.connection();

    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM packages WHERE name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if !exists {
        return Err(format!("Package is not installed: {name}"));
    }

    let installed_map = load_installed_map(&db)?;
    let cleanup_candidates = find_cleanup_candidates(&installed_map, name)
        .into_iter()
        .filter(|candidate| candidate != name)
        .collect::<Vec<_>>();

    let version: String = conn
        .query_row(
            "SELECT version FROM packages WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    let mut statement = conn
        .prepare(
            "SELECT path FROM owned_files
             WHERE package_name = ?1
             ORDER BY length(path) DESC",
        )
        .map_err(|e| e.to_string())?;

    let paths = statement
        .query_map([name], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    drop(statement);

    let total = paths.len();
    let mut removed = 0usize;
    let mut missing = 0usize;

    for (index, value) in paths.iter().enumerate() {
        let relative = safe_relative_path(value)?;
        let target = root.join(relative);

        progress(UninstallProgress::RemovingFile {
            current: index + 1,
            total,
            path: value.clone(),
        });

        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_file() => {
                fs::remove_file(&target)
                    .map_err(|e| format!("Cannot remove {}: {e}", target.display()))?;
                removed += 1;
            }
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to follow unexpected symlink: {}",
                    target.display()
                ));
            }
            Ok(_) => {
                return Err(format!(
                    "Refusing to remove unexpected non-file: {}",
                    target.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing += 1;
            }
            Err(error) => return Err(error.to_string()),
        }
    }

    progress(UninstallProgress::CleaningDirectories);

    let mut directories = 0usize;

    for value in &paths {
        let mut parent = root.join(safe_relative_path(value)?);
        parent.pop();

        while parent != root && parent.starts_with(root) {
            match fs::remove_dir(&parent) {
                Ok(()) => {
                    directories += 1;
                }
                Err(_) => break,
            }

            if !parent.pop() {
                break;
            }
        }
    }

    progress(UninstallProgress::Recording);

    conn.execute("DELETE FROM packages WHERE name = ?1", [name])
        .map_err(|e| {
            format!("Files were removed, but the package database record could not be deleted: {e}")
        })?;

    let receipt_path = receipts_dir(root).join(format!("{name}.toml"));
    if let Err(error) = fs::remove_file(&receipt_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!(
                "Warning: removed {name}, but could not delete receipt {}: {error}",
                receipt_path.display()
            );
        }
    }

    let summary = UninstallSummary {
        name: name.to_string(),
        version,
        removed,
        missing,
        directories,
        cleanup_candidates,
    };

    progress(UninstallProgress::Completed {
        name: summary.name.clone(),
        version: summary.version.clone(),
        removed: summary.removed,
        missing: summary.missing,
        directories: summary.directories,
    });

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("opm-pm-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_package(root: &Path, name: &str, version: &str, file_rel: &str, contents: &[u8]) {
        let db = open_database(root).unwrap();
        let full = root.join(file_rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, contents).unwrap();
        let hash = sha256_file(&full).unwrap();

        db.connection()
            .execute(
                "INSERT INTO packages (name, version, source, source_reference, sha256)
                 VALUES (?1, ?2, 'github', 'owner/repo', ?3)",
                params![name, version, hash],
            )
            .unwrap();
        db.connection()
            .execute(
                "INSERT INTO owned_files (path, package_name, file_type)
                 VALUES (?1, ?2, 'file')",
                params![file_rel, name],
            )
            .unwrap();

        let receipt = PackageReceipt {
            format_version: 1,
            package: ReceiptPackage {
                name: name.into(),
                version: version.into(),
                installed_at: "unix:1".into(),
                install_reason: InstallReason::Explicit,
            },
            source: ReceiptSource {
                provider: "github".into(),
                repository: "owner/repo".into(),
                reference: Some(format!("v{version}")),
            },
            release: None,
            source_build: None,
            platform: ReceiptPlatform {
                os: "android".into(),
                architecture: "aarch64".into(),
            },
            ownership: ReceiptOwnership {
                files: vec![OwnedFile {
                    path: file_rel.into(),
                    sha256: Some(hash),
                    file_type: OwnedFileType::File,
                }],
            },
            dependencies: ReceiptDependencies::default(),
        };
        ReceiptStore::new(receipts_dir(root))
            .write(&receipt)
            .unwrap();
    }

    #[test]
    fn lists_verifies_and_removes_package_cleanly() {
        let root = temp_root("lifecycle");
        seed_package(&root, "demo", "1.0.0", "bin/demo", b"hello");

        let records = list_installed_records(&root).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "demo");

        let ok = verify_installed("demo", &root).unwrap();
        assert!(ok.is_ok());
        assert_eq!(ok.ok_files, 1);

        // Tamper with file and ensure verify catches checksum mismatch.
        fs::write(root.join("bin/demo"), b"tampered").unwrap();
        let bad = verify_installed("demo", &root).unwrap();
        assert!(!bad.is_ok());
        assert_eq!(bad.modified_files, vec!["bin/demo"]);

        // Remove package and verify database, receipt, and directory cleanup.
        let summary = remove_package_with_progress("demo", &root, |_| {}).unwrap();
        assert_eq!(summary.removed, 1);
        assert_eq!(summary.directories, 1);
        assert!(list_installed_records(&root).unwrap().is_empty());
        assert!(!root.join("bin/demo").exists());
        assert!(!receipts_dir(&root).join("demo.toml").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tracks_dependencies_and_reports_cleanup_candidates_on_remove() {
        let root = temp_root("deps");
        seed_package(&root, "app", "1.0.0", "bin/app", b"app");
        seed_package(&root, "libx", "1.0.0", "lib/libx.so", b"lib");

        let db = open_database(&root).unwrap();
        db.connection()
            .execute(
                "UPDATE packages SET explicitly_installed = 0 WHERE name = 'libx'",
                [],
            )
            .unwrap();
        db.connection()
            .execute(
                "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
                 VALUES ('app', 'libx', '^1.0', 'runtime')",
                [],
            )
            .unwrap();

        let info = package_info("app", &root).unwrap();
        assert_eq!(info.dependencies.len(), 1);
        assert_eq!(info.dependencies[0].0, "libx");

        let lib_info = package_info("libx", &root).unwrap();
        assert_eq!(lib_info.required_by, vec!["app"]);

        let summary = remove_package_with_progress("app", &root, |_| {}).unwrap();
        assert_eq!(summary.cleanup_candidates, vec!["libx"]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_restores_upgrade_backup_and_cleans_new_files() {
        let root = temp_root("rollback");
        let original = root.join("bin/app");
        let backup = root.join(".opm-state/bkp/app");
        let new_file = root.join("bin/extra");

        fs::create_dir_all(original.parent().unwrap()).unwrap();
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(&backup, b"v1").unwrap();
        fs::write(&original, b"v2").unwrap();
        fs::write(&new_file, b"extra").unwrap();

        let fail = installation_rollback_failure(
            "DB commit failed",
            "simulated",
            &[original.clone(), new_file.clone()],
            &[(backup, original.clone())],
        );
        assert!(!fail.critical);
        assert_eq!(fs::read(&original).unwrap(), b"v1");
        assert!(!new_file.exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn verify_detects_missing_modified_and_unexpected_symlink() {
        let root = temp_root("verify-cases");
        seed_package(&root, "tool", "1.0.0", "bin/tool", b"original");

        // Missing file
        fs::remove_file(root.join("bin/tool")).unwrap();
        let missing = verify_installed("tool", &root).unwrap();
        assert!(!missing.is_ok());
        assert_eq!(missing.missing_files, vec!["bin/tool"]);

        // Unexpected symlink replacing owned file
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/bin/sh", root.join("bin/tool")).unwrap();
            let sym = verify_installed("tool", &root).unwrap();
            assert!(!sym.is_ok());
            assert_eq!(sym.symlink_violations, vec!["bin/tool"]);
            // remove_package must refuse to follow unexpected symlink
            assert!(
                remove_package_with_progress("tool", &root, |_| {})
                    .unwrap_err()
                    .contains("symlink")
            );
            fs::remove_file(root.join("bin/tool")).unwrap();
        }

        // Unexpected directory replacing owned file
        fs::create_dir_all(root.join("bin/tool")).unwrap();
        let dir_replace = verify_installed("tool", &root).unwrap();
        assert!(!dir_replace.is_ok());
        assert_eq!(dir_replace.modified_files, vec!["bin/tool"]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn database_cascades_deletes_and_rolls_back_failed_transactions() {
        let root = temp_root("db-tx");
        seed_package(&root, "parent", "1.0.0", "bin/parent", b"p");
        let db = open_database(&root).unwrap();
        let conn = db.connection();

        assert!(db.foreign_keys_enabled().unwrap());

        conn.execute(
            "INSERT INTO package_dependencies (owner_package, dependency_name, required_version, kind)
             VALUES ('parent', 'dep-a', '^1.0', 'runtime')",
            [],
        )
        .unwrap();

        // Duplicate primary key inside transaction must roll back cleanly.
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let dup_err = conn.execute(
            "INSERT INTO packages (name, version, source) VALUES ('parent', '2.0.0', 'github')",
            [],
        );
        assert!(dup_err.is_err());
        conn.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(db.package_count().unwrap(), 1);

        // Foreign key enforcement rejects orphan rows.
        let fk_err = conn.execute(
            "INSERT INTO owned_files (path, package_name, file_type)
             VALUES ('bin/orphan', 'nonexistent', 'file')",
            [],
        );
        assert!(fk_err.is_err());

        // ON DELETE CASCADE cleans up owned_files and package_dependencies.
        conn.execute("DELETE FROM packages WHERE name = 'parent'", [])
            .unwrap();
        let dep_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM package_dependencies", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(dep_count, 0);
        assert_eq!(db.owned_file_count().unwrap(), 0);

        let _ = fs::remove_dir_all(root);
    }
}
