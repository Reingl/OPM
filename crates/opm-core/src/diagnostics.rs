//! System diagnostics, integrity auditing, cache inspection, cleanup, repair, and logs.
//!
//! Provides structured, testable primitives backing `opm doctor`, `opm audit`,
//! `opm repair`, `opm cache`, `opm clean`, and `opm logs`.

use crate::audio_assets::{AudioIssue, resolve_audio_directory, verify_audio_directory};
use crate::installed::InstalledDatabase;
use crate::package_manager::{PackageVerifyReport, list_installed_records, verify_installed};
use crate::platform_env::PlatformEnv;
use crate::receipts::ReceiptStore;
use opm_config::OpmConfig;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Status severity for an individual diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warning,
    Error,
}

impl CheckStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warning => "WARN",
            Self::Error => "FAIL",
        }
    }
}

/// One diagnostic check result displayed by `opm doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticCheck {
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    pub details: Vec<String>,
}

/// Complete report produced by `opm doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub checks: Vec<DiagnosticCheck>,
}

impl DoctorReport {
    pub fn has_errors(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Error)
    }

    pub fn warning_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warning)
            .count()
    }

    pub fn error_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Error)
            .count()
    }
}

/// Inputs required to run `opm doctor` deterministically (including in tests).
pub struct DoctorContext<'a> {
    pub opm_version: &'a str,
    pub executable: Option<&'a Path>,
    pub config: &'a OpmConfig,
    pub config_path: Option<&'a Path>,
    pub install_root: &'a Path,
    pub data_dir: &'a Path,
    pub env_audio_dir: Option<&'a str>,
    pub cwd: Option<&'a Path>,
}

/// Inspect OPM executable, platform, configuration, SQLite DB, receipts, audio assets,
/// cache/staging directories, repository config, and basic directory permissions.
pub fn run_doctor(ctx: &DoctorContext<'_>) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. Executable
    match ctx.executable {
        Some(exe) if exe.is_file() => checks.push(DiagnosticCheck {
            name: "Executable".into(),
            status: CheckStatus::Ok,
            summary: format!("{} (v{})", exe.display(), ctx.opm_version),
            details: Vec::new(),
        }),
        Some(exe) => checks.push(DiagnosticCheck {
            name: "Executable".into(),
            status: CheckStatus::Warning,
            summary: format!("Executable path not readable: {}", exe.display()),
            details: Vec::new(),
        }),
        None => checks.push(DiagnosticCheck {
            name: "Executable".into(),
            status: CheckStatus::Warning,
            summary: "Could not determine current executable path".into(),
            details: Vec::new(),
        }),
    }

    // 2. Platform compatibility
    let plat = PlatformEnv::detect_live();
    let plat_status = if plat.is_supported_target() {
        CheckStatus::Ok
    } else {
        CheckStatus::Warning
    };
    checks.push(DiagnosticCheck {
        name: "Platform".into(),
        status: plat_status,
        summary: format!(
            "{} (termux={}, personality={})",
            plat.target_id(),
            plat.is_termux,
            plat.personality_id()
        ),
        details: if plat.is_supported_target() {
            Vec::new()
        } else {
            vec!["Host target is outside primary tested targets (android-aarch64, linux-aarch64, linux-x86_64).".into()]
        },
    });

    // 3. Configuration
    checks.push(check_configuration(ctx.config_path));

    // 4. SQLite Database & 5. Receipts consistency
    let state_dir = ctx.install_root.join(".opm-state");
    let db_path = state_dir.join("installed.sqlite3");
    let receipts_dir = state_dir.join("receipts");
    checks.push(check_database(&db_path));
    checks.push(check_receipts_consistency(&db_path, &receipts_dir));

    // 6. Audio discovery, manifest & SHA-256 checksums (never fatal to core PM!)
    checks.push(check_audio(ctx));

    // 7. Cache / stale staging directories
    let cache = inspect_cache(ctx.install_root, ctx.data_dir);
    checks.push(DiagnosticCheck {
        name: "Cache & Staging".into(),
        status: if cache.stale_staging_entries.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        summary: format!(
            "{} stale staging item(s), {} bytes total",
            cache.stale_staging_entries.len(),
            cache.total_bytes
        ),
        details: if cache.stale_staging_entries.is_empty() {
            Vec::new()
        } else {
            vec!["Run `opm clean` to preview and remove stale staging artifacts.".into()]
        },
    });

    // 8. Repository metadata & cache health
    let repo_count = ctx.config.repositories.sources.len();
    let mut repo_details = Vec::new();
    let mut stale_count = 0usize;
    let mut invalid_repo_count = 0usize;
    for r in &ctx.config.repositories.sources {
        if !r.url.trim().is_empty() && !r.url.starts_with("https://") {
            invalid_repo_count += 1;
            repo_details.push(format!("Non-HTTPS repository URL: {} ({})", r.name, r.url));
        }
        let info = crate::repository::inspect_cached_index(ctx.data_dir, r);
        if let Some(err) = info.error {
            stale_count += 1;
            repo_details.push(format!("Repository '{}': {err}", r.name));
        } else if info.stale {
            stale_count += 1;
            repo_details.push(format!(
                "Repository '{}' cached index is stale (run `opm repo sync`)",
                r.name
            ));
        }
    }
    checks.push(DiagnosticCheck {
        name: "Repositories".into(),
        status: if invalid_repo_count > 0 || stale_count > 0 {
            CheckStatus::Warning
        } else {
            CheckStatus::Ok
        },
        summary: if repo_count == 0 {
            "No custom binary repositories configured (using direct GitHub mode)".into()
        } else {
            format!("{repo_count} configured source(s), {stale_count} stale/unsynced")
        },
        details: repo_details,
    });

    // 9. Runtime assets manifest (if installed alongside executable)
    if let Some(exe) = ctx.executable {
        let share_dir = crate::runtime_assets::default_share_install_dir(exe, ctx.data_dir);
        if share_dir
            .join(crate::runtime_assets::RUNTIME_MANIFEST_FILENAME)
            .is_file()
        {
            let report = crate::runtime_assets::verify_runtime_assets(&share_dir, ctx.opm_version);
            checks.push(DiagnosticCheck {
                name: "Runtime Assets".into(),
                status: if report.is_ok() {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Warning
                },
                summary: format!(
                    "{}/{} verified in {} (manifest v{})",
                    report.ok,
                    report.checked,
                    share_dir.display(),
                    report.manifest_version.as_deref().unwrap_or("?")
                ),
                details: report.issues,
            });
        }
    }

    // 10. Dependency consistency across installed packages
    checks.push(check_dependencies(ctx.install_root));

    // 11. Permissions check
    checks.push(check_permissions(ctx.install_root, ctx.data_dir));

    DoctorReport { checks }
}

fn check_dependencies(install_root: &Path) -> DiagnosticCheck {
    let db_path = install_root.join(".opm-state/installed.sqlite3");
    if !db_path.exists() {
        return DiagnosticCheck {
            name: "Dependencies".into(),
            status: CheckStatus::Ok,
            summary: "No installed packages to check".into(),
            details: Vec::new(),
        };
    }

    let Ok(db) = InstalledDatabase::open(&db_path) else {
        return DiagnosticCheck {
            name: "Dependencies".into(),
            status: CheckStatus::Error,
            summary: "Cannot open package database to verify dependencies".into(),
            details: Vec::new(),
        };
    };

    let conn = db.connection();
    let installed: std::collections::BTreeMap<String, semver::Version> = conn
        .prepare("SELECT name, version FROM packages")
        .ok()
        .and_then(|mut s| {
            let rows = s
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .ok()?
                .filter_map(Result::ok)
                .filter_map(|(n, v)| semver::Version::parse(&v).ok().map(|pv| (n, pv)))
                .collect();
            Some(rows)
        })
        .unwrap_or_default();

    let mut issues = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT owner_package, dependency_name, required_version FROM package_dependencies WHERE kind = 'runtime'",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for row in rows.flatten() {
                let (owner, dep, req_str) = row;
                match installed.get(&dep) {
                    None => issues.push(format!("{owner} requires missing runtime dependency '{dep}' ({req_str})")),
                    Some(ver) => {
                        if let Ok(req) = semver::VersionReq::parse(&req_str) {
                            if !req.matches(ver) {
                                issues.push(format!("{owner} requires '{dep}' {req_str}, but {ver} is installed"));
                            }
                        }
                    }
                }
            }
        }
    }

    DiagnosticCheck {
        name: "Dependencies".into(),
        status: if issues.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Error
        },
        summary: if issues.is_empty() {
            format!(
                "All runtime dependencies satisfied ({} package(s))",
                installed.len()
            )
        } else {
            format!("{} dependency issue(s) detected", issues.len())
        },
        details: issues,
    }
}

fn check_configuration(config_path: Option<&Path>) -> DiagnosticCheck {
    match config_path {
        None => DiagnosticCheck {
            name: "Configuration".into(),
            status: CheckStatus::Ok,
            summary: "Using built-in defaults (no config file found)".into(),
            details: Vec::new(),
        },
        Some(path) if !path.exists() => DiagnosticCheck {
            name: "Configuration".into(),
            status: CheckStatus::Ok,
            summary: format!("Using defaults ({} does not exist)", path.display()),
            details: Vec::new(),
        },
        Some(path) => match fs::read_to_string(path) {
            Err(e) => DiagnosticCheck {
                name: "Configuration".into(),
                status: CheckStatus::Error,
                summary: format!("Cannot read {}: {e}", path.display()),
                details: Vec::new(),
            },
            Ok(content) => match OpmConfig::parse_with_warnings(&content) {
                Ok((_, warnings)) if warnings.is_empty() => DiagnosticCheck {
                    name: "Configuration".into(),
                    status: CheckStatus::Ok,
                    summary: format!("Valid ({})", path.display()),
                    details: Vec::new(),
                },
                Ok((_, warnings)) => DiagnosticCheck {
                    name: "Configuration".into(),
                    status: CheckStatus::Warning,
                    summary: format!(
                        "Loaded with {} warning(s) ({})",
                        warnings.len(),
                        path.display()
                    ),
                    details: warnings,
                },
                Err(e) => DiagnosticCheck {
                    name: "Configuration".into(),
                    status: CheckStatus::Error,
                    summary: format!("Invalid configuration in {}", path.display()),
                    details: vec![e],
                },
            },
        },
    }
}

fn check_database(db_path: &Path) -> DiagnosticCheck {
    if !db_path.exists() {
        return DiagnosticCheck {
            name: "Package Database".into(),
            status: CheckStatus::Ok,
            summary: format!("Not yet initialized ({})", db_path.display()),
            details: Vec::new(),
        };
    }

    match InstalledDatabase::open(db_path) {
        Err(e) => DiagnosticCheck {
            name: "Package Database".into(),
            status: CheckStatus::Error,
            summary: "Cannot open installed package database".into(),
            details: vec![e.to_string()],
        },
        Ok(db) => {
            let integrity: Result<String, _> =
                db.connection()
                    .query_row("PRAGMA integrity_check;", [], |r| r.get(0));
            let fk = db.foreign_keys_enabled().unwrap_or(false);
            let pkg_count = db.package_count().unwrap_or(0);
            match integrity {
                Ok(msg) if msg == "ok" => DiagnosticCheck {
                    name: "Package Database".into(),
                    status: if fk {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Warning
                    },
                    summary: format!("{pkg_count} package(s), integrity ok, fk={fk}"),
                    details: Vec::new(),
                },
                Ok(msg) => DiagnosticCheck {
                    name: "Package Database".into(),
                    status: CheckStatus::Error,
                    summary: "SQLite integrity check reported errors".into(),
                    details: vec![msg],
                },
                Err(e) => DiagnosticCheck {
                    name: "Package Database".into(),
                    status: CheckStatus::Error,
                    summary: "SQLite integrity check failed".into(),
                    details: vec![e.to_string()],
                },
            }
        }
    }
}

fn check_receipts_consistency(db_path: &Path, receipts_dir: &Path) -> DiagnosticCheck {
    if !db_path.exists() && !receipts_dir.exists() {
        return DiagnosticCheck {
            name: "Receipts".into(),
            status: CheckStatus::Ok,
            summary: "No packages or receipts yet".into(),
            details: Vec::new(),
        };
    }

    let db_names: BTreeSet<String> = if db_path.exists() {
        InstalledDatabase::open(db_path)
            .ok()
            .and_then(|db| {
                let mut stmt = db.connection().prepare("SELECT name FROM packages").ok()?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .ok()?
                    .filter_map(Result::ok)
                    .collect();
                Some(rows)
            })
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };

    let store = ReceiptStore::new(receipts_dir);
    let receipt_names: BTreeSet<String> = store.list().unwrap_or_default().into_iter().collect();

    let mut details = Vec::new();
    let missing_receipts: Vec<&String> = db_names.difference(&receipt_names).collect();
    let orphan_receipts: Vec<&String> = receipt_names.difference(&db_names).collect();
    let mut invalid_receipts = Vec::new();

    for name in &receipt_names {
        if let Err(e) = store.read(name) {
            invalid_receipts.push(format!("{name}: {e}"));
        }
    }

    for name in &missing_receipts {
        details.push(format!(
            "Installed package '{name}' is missing its TOML receipt."
        ));
    }
    for name in &orphan_receipts {
        details.push(format!(
            "Orphan receipt '{name}.toml' has no database record."
        ));
    }
    for err in &invalid_receipts {
        details.push(format!("Invalid receipt {err}"));
    }

    let status = if !missing_receipts.is_empty() || !invalid_receipts.is_empty() {
        CheckStatus::Error
    } else if !orphan_receipts.is_empty() {
        CheckStatus::Warning
    } else {
        CheckStatus::Ok
    };

    let summary = if details.is_empty() {
        format!("{} receipt(s) consistent with database", db_names.len())
    } else {
        format!(
            "{} missing, {} orphan, {} invalid receipt(s)",
            missing_receipts.len(),
            orphan_receipts.len(),
            invalid_receipts.len()
        )
    };

    DiagnosticCheck {
        name: "Receipts".into(),
        status,
        summary,
        details,
    }
}

fn check_audio(ctx: &DoctorContext<'_>) -> DiagnosticCheck {
    let discovery = resolve_audio_directory(
        ctx.env_audio_dir,
        ctx.config.audio.directory.as_deref(),
        ctx.executable,
        ctx.data_dir,
        ctx.cwd,
    );

    let mut details = discovery.warnings.clone();
    let Some(dir) = discovery.directory else {
        return DiagnosticCheck {
            name: "Audio Assets".into(),
            status: CheckStatus::Warning,
            summary: "No audio directory found (package management continues unaffected)".into(),
            details,
        };
    };

    let report = verify_audio_directory(&dir, ctx.opm_version);
    if report.is_ok() && details.is_empty() {
        return DiagnosticCheck {
            name: "Audio Assets".into(),
            status: CheckStatus::Ok,
            summary: format!(
                "{}/{} verified in {} (manifest v{})",
                report.ok_assets,
                report.checked_assets,
                dir.display(),
                report.manifest_version.as_deref().unwrap_or("?")
            ),
            details: Vec::new(),
        };
    }

    for issue in &report.issues {
        if !matches!(issue, AudioIssue::MissingDirectory(_)) {
            details.push(issue.description());
        }
    }

    let summary = if report.checked_assets > 0 {
        format!(
            "{}/{} verified in {} ({} issue(s); non-fatal)",
            report.ok_assets,
            report.checked_assets,
            dir.display(),
            details.len()
        )
    } else {
        format!(
            "Audio resources at {} have {} issue(s) (non-fatal)",
            dir.display(),
            details.len()
        )
    };

    DiagnosticCheck {
        name: "Audio Assets".into(),
        status: CheckStatus::Warning,
        summary,
        details,
    }
}

fn check_permissions(install_root: &Path, data_dir: &Path) -> DiagnosticCheck {
    let mut details = Vec::new();
    for (label, path) in [("install root", install_root), ("data dir", data_dir)] {
        if !path.exists() {
            continue;
        }
        match fs::metadata(path) {
            Ok(meta) if meta.permissions().readonly() => {
                details.push(format!("{label} is read-only: {}", path.display()));
            }
            Err(e) => {
                details.push(format!("Cannot inspect {label} {}: {e}", path.display()));
            }
            _ => {}
        }
    }

    DiagnosticCheck {
        name: "Permissions".into(),
        status: if details.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        summary: if details.is_empty() {
            "Accessible".into()
        } else {
            format!("{} permission issue(s)", details.len())
        },
        details,
    }
}

/// Summary of auditing all installed packages against their SHA-256 receipts.
#[derive(Debug, Clone)]
pub struct SystemAuditReport {
    pub packages: Vec<PackageVerifyReport>,
    pub errors: Vec<(String, String)>,
}

impl SystemAuditReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty() && self.packages.iter().all(PackageVerifyReport::is_ok)
    }
}

/// Verify every installed OPM-managed package in `install_root`.
pub fn run_audit(install_root: &Path) -> Result<SystemAuditReport, String> {
    if !install_root.join(".opm-state/installed.sqlite3").exists() {
        return Ok(SystemAuditReport {
            packages: Vec::new(),
            errors: Vec::new(),
        });
    }
    let records = list_installed_records(install_root)?;
    let mut packages = Vec::new();
    let mut errors = Vec::new();

    for rec in records {
        match verify_installed(&rec.name, install_root) {
            Ok(report) => packages.push(report),
            Err(e) => errors.push((rec.name, e)),
        }
    }

    Ok(SystemAuditReport { packages, errors })
}

/// Cache and staging directory summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSummary {
    pub state_dir: PathBuf,
    pub data_dir: PathBuf,
    pub stale_staging_entries: Vec<PathBuf>,
    pub crash_report_count: usize,
    pub total_bytes: u64,
}

/// Inspect stale install/audio staging directories and crash/cache files without deleting anything.
pub fn inspect_cache(install_root: &Path, data_dir: &Path) -> CacheSummary {
    let state_dir = install_root.join(".opm-state");
    let mut stale = Vec::new();
    let mut total_bytes = 0u64;

    if let Ok(entries) = fs::read_dir(&state_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("install-")
                || name.starts_with(".opm-runtime-stage-")
                || name.starts_with(".opm-runtime-backup-")
                || name.ends_with(".part")
                || name.ends_with(".tmp")
            {
                let p = entry.path();
                total_bytes = total_bytes.saturating_add(path_size_recursive(&p));
                stale.push(p);
            }
        }
    }

    let history_path = data_dir.join("download-history.sqlite3");
    if history_path.is_file() {
        total_bytes = total_bytes.saturating_add(path_size_recursive(&history_path));
    }

    let crash_dir = data_dir.join("crash-reports");
    let crash_report_count = fs::read_dir(&crash_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("txt"))
                .count()
        })
        .unwrap_or(0);

    stale.sort();
    CacheSummary {
        state_dir,
        data_dir: data_dir.to_path_buf(),
        stale_staging_entries: stale,
        crash_report_count,
        total_bytes,
    }
}

/// Discover preserved self-update recovery backups/staging files next to `executable`
/// without deleting or modifying them.
pub fn list_recovery_backups(executable: &Path) -> Vec<(PathBuf, u64)> {
    let Some(parent) = executable.parent() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".opm.") && (name.ends_with(".backup") || name.ends_with(".update"))
            {
                let p = entry.path();
                let size = fs::symlink_metadata(&p).map(|m| m.len()).unwrap_or(0);
                found.push((p, size));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Remove stale staging directories/files safely.
pub fn clean_stale_entries(entries: &[PathBuf]) -> (usize, Vec<String>) {
    let mut removed = 0usize;
    let mut failures = Vec::new();

    for path in entries {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let res = if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        match res {
            Ok(()) => removed += 1,
            Err(e) => failures.push(format!("{}: {e}", path.display())),
        }
    }

    (removed, failures)
}

/// Action proposed by `opm repair`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairAction {
    pub description: String,
    pub destructive: bool,
    pub target: PathBuf,
    pub kind: RepairKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairKind {
    RemoveStaleStaging,
    RemoveOrphanReceipt,
}

/// Plan safe and confirmation-gated repairs for `install_root`.
pub fn plan_repairs(install_root: &Path, data_dir: &Path) -> Vec<RepairAction> {
    let mut actions = Vec::new();
    let cache = inspect_cache(install_root, data_dir);
    for path in cache.stale_staging_entries {
        actions.push(RepairAction {
            description: format!("Remove stale staging artifact: {}", path.display()),
            destructive: false,
            target: path,
            kind: RepairKind::RemoveStaleStaging,
        });
    }

    let state_dir = install_root.join(".opm-state");
    let db_path = state_dir.join("installed.sqlite3");
    let receipts_dir = state_dir.join("receipts");
    if db_path.exists() && receipts_dir.is_dir() {
        let db_names: BTreeSet<String> = InstalledDatabase::open(&db_path)
            .ok()
            .and_then(|db| {
                let mut stmt = db.connection().prepare("SELECT name FROM packages").ok()?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .ok()?
                    .filter_map(Result::ok)
                    .collect();
                Some(rows)
            })
            .unwrap_or_default();

        if let Ok(receipts) = ReceiptStore::new(&receipts_dir).list() {
            for name in receipts {
                if !db_names.contains(&name) {
                    actions.push(RepairAction {
                        description: format!("Remove orphan receipt '{name}.toml' (no DB record)"),
                        destructive: true,
                        target: receipts_dir.join(format!("{name}.toml")),
                        kind: RepairKind::RemoveOrphanReceipt,
                    });
                }
            }
        }
    }

    actions
}

/// Execute selected repair actions safely.
pub fn execute_repairs(
    actions: &[RepairAction],
    allow_destructive: bool,
) -> (usize, usize, Vec<String>) {
    let mut applied = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();

    for action in actions {
        if action.destructive && !allow_destructive {
            skipped += 1;
            continue;
        }
        let meta = match fs::symlink_metadata(&action.target) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                errors.push(format!("{}: {e}", action.target.display()));
                continue;
            }
        };
        let res = if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(&action.target)
        } else {
            fs::remove_file(&action.target)
        };
        match res {
            Ok(()) => applied += 1,
            Err(e) => errors.push(format!("{}: {e}", action.target.display())),
        }
    }

    (applied, skipped, errors)
}

/// List crash report log paths newest-first.
pub fn list_logs(data_dir: &Path, limit: usize) -> Vec<PathBuf> {
    let crash_dir = data_dir.join("crash-reports");
    let Ok(entries) = fs::read_dir(&crash_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("txt"))
        .collect();
    files.sort();
    files.reverse();
    files.truncate(limit);
    files
}

fn path_size_recursive(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if meta.is_dir() {
        return fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| path_size_recursive(&e.path()))
                    .sum()
            })
            .unwrap_or(0);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("opm-diag-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn doctor_reports_missing_audio_as_warning_not_error() {
        let root = temp_dir("doctor");
        let data = root.join("data");
        let install = root.join("root");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&install).unwrap();

        let cfg = OpmConfig::default();
        let report = run_doctor(&DoctorContext {
            opm_version: "0.1.12",
            executable: None,
            config: &cfg,
            config_path: None,
            install_root: &install,
            data_dir: &data,
            env_audio_dir: Some("/nonexistent/audio"),
            cwd: None,
        });

        assert!(!report.has_errors(), "audio issues must not be errors");
        let audio = report
            .checks
            .iter()
            .find(|c| c.name == "Audio Assets")
            .unwrap();
        assert_eq!(audio.status, CheckStatus::Warning);
        assert!(audio.details.iter().any(|d| d.contains("OPM_AUDIO_DIR")));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn doctor_and_repair_detect_orphan_receipt_and_stale_staging() {
        let root = temp_dir("repair");
        let data = root.join("data");
        let install = root.join("root");
        let state = install.join(".opm-state");
        let receipts = state.join("receipts");
        let stale = state.join("install-999-123");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&receipts).unwrap();
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("leftover"), b"tmp").unwrap();

        let _db = InstalledDatabase::open(state.join("installed.sqlite3")).unwrap();
        fs::write(receipts.join("ghost.toml"), b"invalid").unwrap();

        let actions = plan_repairs(&install, &data);
        assert_eq!(actions.len(), 2);

        // Safe-only run removes stale staging and preserves orphan receipt
        let (applied, skipped, errors) = execute_repairs(&actions, false);
        assert_eq!(applied, 1);
        assert_eq!(skipped, 1);
        assert!(errors.is_empty());
        assert!(!stale.exists());
        assert!(receipts.join("ghost.toml").exists());

        // Confirmed destructive run removes orphan receipt
        let (applied2, _, _) = execute_repairs(&actions, true);
        assert_eq!(applied2, 1);
        assert!(!receipts.join("ghost.toml").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspect_cache_and_list_logs_work() {
        let root = temp_dir("cache");
        let data = root.join("data");
        let install = root.join("root");
        let crash_dir = data.join("crash-reports");
        fs::create_dir_all(&crash_dir).unwrap();
        fs::create_dir_all(&install).unwrap();
        fs::write(crash_dir.join("OPM-1.txt"), b"log1").unwrap();
        fs::write(crash_dir.join("OPM-2.txt"), b"log2").unwrap();

        let summary = inspect_cache(&install, &data);
        assert_eq!(summary.crash_report_count, 2);

        let logs = list_logs(&data, 1);
        assert_eq!(logs.len(), 1);
        assert!(logs[0].ends_with("OPM-2.txt"));

        let _ = fs::remove_dir_all(root);
    }
}
