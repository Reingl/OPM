//! Stable OPM error codes and diagnostic descriptions.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    OperationFailed,
    // Critical failures
    UnexpectedPanic,
    CriticalSelfUpdate,
    RollbackFailed,
    CriticalInstallFailure,
    CriticalDatabaseFailure,
    CriticalFilesystemFailure,

    // Recovery
    RecoveryFailed,
    RecoveryDataMissing,
    RecoveryAborted,

    // Warnings
    SecurityRisk,
    RepositoryArchived,
    RepositoryUnverified,

    // Network
    NetworkUnavailable,
    RepositoryUnavailable,

    // Package
    InvalidManifest,
    ChecksumMismatch,
    PackageNotFound,
    UnsupportedArchitecture,
    DuplicatePackage,
    DependencyConflict,

    // System
    InsufficientStorage,
    PermissionDenied,
    RepositoryBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Critical,
    Error,
    Warning,
}

pub struct ErrorInfo {
    pub code: &'static str,
    pub title: &'static str,
    pub severity: Severity,
    pub description: &'static str,
    pub possible_causes: &'static [&'static str],
    pub recovery_hint: &'static str,
}

impl ErrorCode {
    pub const fn info(self) -> ErrorInfo {
        use ErrorCode::*;

        match self {
            OperationFailed => ErrorInfo {
                code: "OPM-E0001",
                title: "Operation failed",
                severity: Severity::Error,
                description: "OPM could not complete the requested operation.",
                possible_causes: &[
                    "An underlying operation returned an error",
                    "A required resource was unavailable",
                    "Additional diagnostic information is needed",
                ],
                recovery_hint: "Inspect the error details above and verify the inputs before retrying.",
            },
            UnexpectedPanic => ErrorInfo {
                code: "OPM-C0001",
                title: "Unexpected internal panic",
                severity: Severity::Critical,
                description: "OPM encountered an unexpected internal failure.",
                possible_causes: &[
                    "Unexpected internal program state",
                    "An unhandled edge case or software defect",
                    "Invalid data reaching an internal operation",
                ],
                recovery_hint: "Preserve the generated crash report and inspect installed package state before retrying.",
            },
            CriticalSelfUpdate => ErrorInfo {
                code: "OPM-C0002",
                title: "Critical self-update failure",
                severity: Severity::Critical,
                description: "OPM could not safely complete its executable replacement.",
                possible_causes: &[
                    "Executable replacement failed",
                    "Filesystem permissions prevented replacement",
                    "Insufficient storage",
                    "Candidate executable failed verification",
                ],
                recovery_hint: "Keep any existing .opm.*.backup file and confirm `opm --version` still works.",
            },
            RollbackFailed => ErrorInfo {
                code: "OPM-C0003",
                title: "Executable rollback failed",
                severity: Severity::Critical,
                description: "OPM could not restore the previous executable.",
                possible_causes: &[
                    "Previous executable backup is missing",
                    "Filesystem permissions prevented restoration",
                    "Filesystem operation failed",
                    "Insufficient storage or filesystem space",
                ],
                recovery_hint: "Do not delete the backup file. Restore it manually to the OPM executable path.",
            },
            CriticalInstallFailure => ErrorInfo {
                code: "OPM-C0004",
                title: "Critical installation failure",
                severity: Severity::Critical,
                description: "OPM could not safely roll back an installation.",
                possible_causes: &[
                    "Installed files could not be removed",
                    "Filesystem permissions changed",
                    "Files were modified or removed externally",
                ],
                recovery_hint: "Inspect the listed paths in the install root before attempting another install.",
            },
            CriticalDatabaseFailure => ErrorInfo {
                code: "OPM-C0005",
                title: "Critical database failure",
                severity: Severity::Critical,
                description: "OPM could not safely access or maintain its package database.",
                possible_causes: &[
                    "Database corruption",
                    "Incomplete database write",
                    "Storage or filesystem failure",
                ],
                recovery_hint: "Back up .opm-state/installed.sqlite3 before attempting repair.",
            },
            CriticalFilesystemFailure => ErrorInfo {
                code: "OPM-C0006",
                title: "Critical filesystem failure",
                severity: Severity::Critical,
                description: "A filesystem operation left OPM in an unsafe state.",
                possible_causes: &[
                    "Filesystem permissions",
                    "Storage device or filesystem error",
                    "Insufficient storage",
                ],
                recovery_hint: "Check available disk space and directory permissions on the target path.",
            },
            RecoveryFailed => ErrorInfo {
                code: "OPM-R0001",
                title: "Automatic recovery failed",
                severity: Severity::Critical,
                description: "OPM could not complete its recovery procedure.",
                possible_causes: &[
                    "Recovery operation failed",
                    "Required backup or recovery data is unavailable",
                    "Filesystem permissions prevented recovery",
                ],
                recovery_hint: "Preserve all backup files and follow the printed manual restore command.",
            },
            RecoveryDataMissing => ErrorInfo {
                code: "OPM-R0002",
                title: "Recovery data unavailable",
                severity: Severity::Error,
                description: "Required recovery data could not be found.",
                possible_causes: &[
                    "Backup was deleted or moved",
                    "Temporary recovery data was not created",
                    "Storage cleanup removed required files",
                ],
                recovery_hint: "Reinstall OPM from a verified release archive if the current binary is damaged.",
            },
            RecoveryAborted => ErrorInfo {
                code: "OPM-R0003",
                title: "Automatic recovery aborted",
                severity: Severity::Critical,
                description: "The user explicitly requested that automatic recovery be stopped before restoration began.",
                possible_causes: &[
                    "The user pressed Ctrl+C during the recovery cancellation window",
                    "The user confirmed recovery cancellation with Q",
                ],
                recovery_hint: "The verified backup was preserved. Run the manual restore command shown below to revert.",
            },
            SecurityRisk => ErrorInfo {
                code: "OPM-W0001",
                title: "Security risk detected",
                severity: Severity::Warning,
                description: "OPM detected a security concern requiring user review.",
                possible_causes: &[
                    "Untrusted or unexpected package metadata",
                    "Checksum or signature information is missing",
                    "A potentially unsafe operation was requested",
                ],
                recovery_hint: "Review the reported evidence carefully before explicitly approving the operation.",
            },
            RepositoryArchived => ErrorInfo {
                code: "OPM-W0002",
                title: "Archived repository",
                severity: Severity::Warning,
                description: "The upstream GitHub repository is archived and no longer under active development.",
                possible_causes: &[
                    "The maintainer archived the repository",
                    "Upstream maintenance and security patching have stopped",
                ],
                recovery_hint: "Check for active forks, advisories, and outdated dependencies before acknowledging installation.",
            },
            RepositoryUnverified => ErrorInfo {
                code: "OPM-W0003",
                title: "Unverified repository or artifact",
                severity: Severity::Warning,
                description: "Insufficient information was available to verify safety, maintenance status, or provenance.",
                possible_causes: &[
                    "Release does not provide SHA-256 checksums",
                    "Security advisory data could not be queried",
                    "API rate limits restricted inspection",
                ],
                recovery_hint: "Inspect the upstream repository directly or retry once API inspection is available.",
            },
            NetworkUnavailable => ErrorInfo {
                code: "OPM-N0001",
                title: "Network unavailable",
                severity: Severity::Error,
                description: "OPM could not establish the required network connection.",
                possible_causes: &[
                    "No network connection",
                    "DNS resolution failure",
                    "Remote server unavailable",
                    "Connection timeout",
                ],
                recovery_hint: "Check your internet connection and retry.",
            },
            RepositoryUnavailable => ErrorInfo {
                code: "OPM-N0002",
                title: "Repository unavailable",
                severity: Severity::Error,
                description: "The requested GitHub repository could not be accessed or inspected.",
                possible_causes: &[
                    "Repository is private, removed, or renamed",
                    "GitHub API rate limit reached",
                    "Temporary upstream service outage",
                ],
                recovery_hint: "Verify the OWNER/REPOSITORY name and retry later if rate-limited.",
            },
            InvalidManifest => ErrorInfo {
                code: "OPM-P0001",
                title: "Invalid package manifest",
                severity: Severity::Error,
                description: "The package manifest could not be parsed or validated.",
                possible_causes: &[
                    "Invalid TOML syntax",
                    "Missing required fields",
                    "Unsupported manifest values",
                ],
                recovery_hint: "Run `opm validate <manifest>` to inspect the validation error.",
            },
            ChecksumMismatch => ErrorInfo {
                code: "OPM-P0002",
                title: "Checksum verification failed",
                severity: Severity::Error,
                description: "The downloaded file does not match its expected checksum.",
                possible_causes: &[
                    "Incomplete or corrupted download",
                    "Unexpected release asset",
                    "Incorrect or outdated checksum",
                ],
                recovery_hint: "Do not execute the file. Retry the download or verify the upstream release checksum.",
            },
            PackageNotFound => ErrorInfo {
                code: "OPM-P0003",
                title: "Package not found",
                severity: Severity::Error,
                description: "The requested package could not be located.",
                possible_causes: &[
                    "Incorrect package name",
                    "Repository or release unavailable",
                    "Package has been removed",
                ],
                recovery_hint: "Check `opm list` for installed packages or verify the repository identifier.",
            },
            UnsupportedArchitecture => ErrorInfo {
                code: "OPM-P0004",
                title: "Unsupported platform or architecture",
                severity: Severity::Error,
                description: "No compatible artifact is available for this operating system and CPU architecture.",
                possible_causes: &[
                    "Release only ships binaries for other operating systems or CPUs",
                    "Linux binaries are not interchangeable with Android/Termux binaries",
                ],
                recovery_hint: "Look for a build targeting your OS/architecture or build from source if supported.",
            },
            DuplicatePackage => ErrorInfo {
                code: "OPM-P0005",
                title: "Package already installed",
                severity: Severity::Error,
                description: "A package with this name is already recorded in the install root.",
                possible_causes: &[
                    "The package was installed previously",
                    "An upgrade was requested without --upgrade",
                ],
                recovery_hint: "Run `opm install --upgrade <repo>` to upgrade or `opm remove <name>` first.",
            },
            DependencyConflict => ErrorInfo {
                code: "OPM-P0006",
                title: "Dependency conflict",
                severity: Severity::Error,
                description: "Required package dependencies are missing or incompatible.",
                possible_causes: &[
                    "A required runtime dependency is not installed",
                    "An installed dependency version does not satisfy the requirement",
                ],
                recovery_hint: "Install or upgrade the listed dependency packages before retrying.",
            },
            InsufficientStorage => ErrorInfo {
                code: "OPM-S0001",
                title: "Insufficient storage",
                severity: Severity::Error,
                description: "The operation requires more available storage.",
                possible_causes: &[
                    "Device storage is nearly full",
                    "Temporary files consumed available space",
                    "Filesystem quota reached",
                ],
                recovery_hint: "Free disk space and remove stale temporary staging directories before retrying.",
            },
            PermissionDenied => ErrorInfo {
                code: "OPM-S0002",
                title: "Permission denied",
                severity: Severity::Error,
                description: "The operating system denied a required operation.",
                possible_causes: &[
                    "Insufficient file or directory permissions",
                    "Target location is protected",
                    "File is locked or otherwise inaccessible",
                ],
                recovery_hint: "Check ownership and permissions on the target install root or executable path.",
            },
            RepositoryBlocked => ErrorInfo {
                code: "OPM-S0003",
                title: "Installation blocked by security policy",
                severity: Severity::Critical,
                description: "A critical integrity or security condition prevented installation.",
                possible_causes: &[
                    "Checksum mismatch or untrusted download host",
                    "Conflicting integrity metadata between release assets",
                    "Critical path traversal or unsafe archive structure",
                ],
                recovery_hint: "Do not bypass integrity checks. Verify the upstream release independently.",
            },
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        use ErrorCode::*;

        const ALL: &[ErrorCode] = &[
            OperationFailed,
            UnexpectedPanic,
            CriticalSelfUpdate,
            RollbackFailed,
            CriticalInstallFailure,
            CriticalDatabaseFailure,
            CriticalFilesystemFailure,
            RecoveryFailed,
            RecoveryDataMissing,
            RecoveryAborted,
            SecurityRisk,
            RepositoryArchived,
            RepositoryUnverified,
            NetworkUnavailable,
            RepositoryUnavailable,
            InvalidManifest,
            ChecksumMismatch,
            PackageNotFound,
            UnsupportedArchitecture,
            DuplicatePackage,
            DependencyConflict,
            InsufficientStorage,
            PermissionDenied,
            RepositoryBlocked,
        ];

        ALL.iter().copied().find(|item| item.info().code == code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_are_unique() {
        let codes = [
            ErrorCode::OperationFailed,
            ErrorCode::UnexpectedPanic,
            ErrorCode::CriticalSelfUpdate,
            ErrorCode::RollbackFailed,
            ErrorCode::CriticalInstallFailure,
            ErrorCode::CriticalDatabaseFailure,
            ErrorCode::CriticalFilesystemFailure,
            ErrorCode::RecoveryFailed,
            ErrorCode::RecoveryDataMissing,
            ErrorCode::RecoveryAborted,
            ErrorCode::SecurityRisk,
            ErrorCode::RepositoryArchived,
            ErrorCode::RepositoryUnverified,
            ErrorCode::NetworkUnavailable,
            ErrorCode::RepositoryUnavailable,
            ErrorCode::InvalidManifest,
            ErrorCode::ChecksumMismatch,
            ErrorCode::PackageNotFound,
            ErrorCode::UnsupportedArchitecture,
            ErrorCode::DuplicatePackage,
            ErrorCode::DependencyConflict,
            ErrorCode::InsufficientStorage,
            ErrorCode::PermissionDenied,
            ErrorCode::RepositoryBlocked,
        ];

        for (index, code) in codes.iter().enumerate() {
            assert!(
                !codes[..index]
                    .iter()
                    .any(|previous| previous.info().code == code.info().code),
                "Duplicate error code: {}",
                code.info().code
            );
            assert!(!code.info().recovery_hint.is_empty());
        }
    }

    #[test]
    fn codes_can_be_looked_up() {
        assert_eq!(
            ErrorCode::from_code("OPM-C0001"),
            Some(ErrorCode::UnexpectedPanic)
        );
        assert_eq!(
            ErrorCode::from_code("OPM-R0003"),
            Some(ErrorCode::RecoveryAborted)
        );
        assert_eq!(
            ErrorCode::from_code("OPM-W0002"),
            Some(ErrorCode::RepositoryArchived)
        );
        assert_eq!(
            ErrorCode::from_code("OPM-S0003"),
            Some(ErrorCode::RepositoryBlocked)
        );
        assert_eq!(ErrorCode::from_code("OPM-UNKNOWN"), None);
    }
}
