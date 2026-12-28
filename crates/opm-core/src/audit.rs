use semver::Version;

/// Metadata for a downloadable release asset from an upstream provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamReleaseAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
    pub content_type: Option<String>,
    /// Optional digest reported by the provider (e.g. `sha256:<hex>`).
    pub digest: Option<String>,
}

/// Information about a release together with its downloadable assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailedRelease {
    pub release: UpstreamRelease,
    pub assets: Vec<UpstreamReleaseAsset>,
}

/// Information about a release obtained from an upstream provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamRelease {
    pub version: String,
    pub title: Option<String>,
    pub published_at: Option<String>,
    pub url: Option<String>,
    pub release_notes: String,
}

/// Result of comparing an installed package with its upstream release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditStatus {
    UpdateAvailable,
    UpToDate,
    InstalledVersionNewer,
    CheckFailed,
}

/// Release notes grouped into useful categories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseChanges {
    pub features: Vec<String>,
    pub fixes: Vec<String>,
    pub improvements: Vec<String>,
    pub breaking_changes: Vec<String>,
    pub security: Vec<String>,
    pub deprecated: Vec<String>,
    pub removed: Vec<String>,
    pub other: Vec<String>,
}

/// Complete audit report for one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub package_name: String,
    pub installed_version: String,
    pub latest_version: Option<String>,
    pub status: AuditStatus,
    pub release: Option<UpstreamRelease>,
    pub changes: ReleaseChanges,
    pub error: Option<String>,
}

/// Normalize a version string by trimming whitespace and stripping at most one leading `v`/`V`.
pub fn normalize_version_str(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
    {
        rest
    } else {
        trimmed
    }
}

/// Parse a semantic version string, allowing a single optional leading `v`/`V`.
pub fn parse_semver(raw: &str) -> Result<Version, semver::Error> {
    Version::parse(normalize_version_str(raw))
}

/// Compare an installed version against a release-provider result.
///
/// `Err` means the provider could not be reached or queried.
/// `Ok(None)` means the provider was checked but returned no release.
pub fn audit_package(
    package_name: impl Into<String>,
    installed_version: &str,
    upstream: Result<Option<UpstreamRelease>, String>,
) -> Result<AuditReport, String> {
    let installed = parse_semver(installed_version)
        .map_err(|error| format!("Invalid installed version: {error}"))?;

    let package_name = package_name.into();

    match upstream {
        Err(error) => Ok(AuditReport {
            package_name,
            installed_version: installed_version.to_string(),
            latest_version: None,
            status: AuditStatus::CheckFailed,
            release: None,
            changes: ReleaseChanges::default(),
            error: Some(error),
        }),

        Ok(None) => Ok(AuditReport {
            package_name,
            installed_version: installed_version.to_string(),
            latest_version: None,
            status: AuditStatus::CheckFailed,
            release: None,
            changes: ReleaseChanges::default(),
            error: Some("No upstream release information was available".into()),
        }),

        Ok(Some(release)) => {
            let latest = parse_semver(&release.version)
                .map_err(|error| format!("Invalid upstream version: {error}"))?;

            let status = match latest.cmp(&installed) {
                std::cmp::Ordering::Greater => AuditStatus::UpdateAvailable,
                std::cmp::Ordering::Equal => AuditStatus::UpToDate,
                std::cmp::Ordering::Less => AuditStatus::InstalledVersionNewer,
            };

            let changes = parse_release_notes(&release.release_notes);

            Ok(AuditReport {
                package_name,
                installed_version: installed_version.to_string(),
                latest_version: Some(release.version.clone()),
                status,
                release: Some(release),
                changes,
                error: None,
            })
        }
    }
}

/// Parse common Markdown release-note headings and bullet points.
///
/// Unknown headings and unlabelled bullet points go into `other`.
pub fn parse_release_notes(content: &str) -> ReleaseChanges {
    #[derive(Clone, Copy)]
    enum Section {
        Features,
        Fixes,
        Improvements,
        Breaking,
        Security,
        Deprecated,
        Removed,
        Other,
    }

    fn classify_heading(heading: &str) -> Section {
        let heading = heading
            .trim()
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim()
            .to_ascii_lowercase();

        if heading.contains("breaking") || heading.contains("migration") {
            Section::Breaking
        } else if heading.contains("security")
            || heading.contains("vulnerabilit")
            || heading.contains("cve")
        {
            Section::Security
        } else if heading.contains("deprecat") {
            Section::Deprecated
        } else if heading.contains("removed") || heading.contains("removal") {
            Section::Removed
        } else if heading.contains("feature")
            || heading.contains("what's new")
            || heading.contains("what is new")
            || heading == "added"
            || heading == "additions"
        {
            Section::Features
        } else if heading.contains("fix") || heading.contains("bug") {
            Section::Fixes
        } else if heading.contains("improv")
            || heading.contains("performance")
            || heading.contains("optimization")
            || heading.contains("change")
        {
            Section::Improvements
        } else {
            Section::Other
        }
    }

    let mut changes = ReleaseChanges::default();
    let mut section = Section::Other;

    for line in content.lines() {
        let trimmed = line.trim();

        if trimmed.is_empty() {
            continue;
        }

        if trimmed.starts_with('#') {
            section = classify_heading(trimmed);
            continue;
        }

        let item = trimmed
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("+ ")
            .trim_start_matches("- [ ] ")
            .trim_start_matches("- [x] ")
            .trim();

        if item.is_empty() {
            continue;
        }

        match section {
            Section::Features => changes.features.push(item.to_string()),
            Section::Fixes => changes.fixes.push(item.to_string()),
            Section::Improvements => changes.improvements.push(item.to_string()),
            Section::Breaking => changes.breaking_changes.push(item.to_string()),
            Section::Security => changes.security.push(item.to_string()),
            Section::Deprecated => changes.deprecated.push(item.to_string()),
            Section::Removed => changes.removed.push(item.to_string()),
            Section::Other => changes.other.push(item.to_string()),
        }
    }

    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str) -> UpstreamRelease {
        UpstreamRelease {
            version: version.into(),
            title: Some(format!("Version {version}")),
            published_at: Some("2026-12-21".into()),
            url: Some("https://example.com/releases".into()),
            release_notes: String::new(),
        }
    }

    #[test]
    fn detects_newer_release() {
        let report = audit_package("hello-world", "1.0.0", Ok(Some(release("1.1.0")))).unwrap();

        assert_eq!(report.status, AuditStatus::UpdateAvailable);
        assert_eq!(report.latest_version.as_deref(), Some("1.1.0"));
    }

    #[test]
    fn detects_up_to_date_package() {
        let report = audit_package("hello-world", "1.1.0", Ok(Some(release("1.1.0")))).unwrap();

        assert_eq!(report.status, AuditStatus::UpToDate);
    }

    #[test]
    fn detects_newer_installed_version() {
        let report = audit_package("hello-world", "2.0.0", Ok(Some(release("1.1.0")))).unwrap();

        assert_eq!(report.status, AuditStatus::InstalledVersionNewer);
    }

    #[test]
    fn reports_provider_failure() {
        let report =
            audit_package("hello-world", "1.0.0", Err("GitHub API unavailable".into())).unwrap();

        assert_eq!(report.status, AuditStatus::CheckFailed);
        assert_eq!(report.error.as_deref(), Some("GitHub API unavailable"));
    }

    #[test]
    fn rejects_invalid_installed_version() {
        assert!(audit_package("hello-world", "invalid", Ok(Some(release("1.1.0")))).is_err());
    }

    #[test]
    fn rejects_invalid_upstream_version() {
        assert!(audit_package("hello-world", "1.0.0", Ok(Some(release("invalid")))).is_err());
    }

    #[test]
    fn categorizes_release_notes() {
        let notes = r#"
## Features
- Added configuration support

## Bug Fixes
- Fixed startup crash

## Improvements
- Reduced memory usage

## Breaking Changes
- Removed an old setting

## Security Fixes
- Patched path traversal check

## Deprecated
- Legacy config alias

## Removed
- Old v0 receipt loader
"#;

        let changes = parse_release_notes(notes);

        assert_eq!(changes.features, vec!["Added configuration support"]);
        assert_eq!(changes.fixes, vec!["Fixed startup crash"]);
        assert_eq!(changes.improvements, vec!["Reduced memory usage"]);
        assert_eq!(changes.breaking_changes, vec!["Removed an old setting"]);
        assert_eq!(changes.security, vec!["Patched path traversal check"]);
        assert_eq!(changes.deprecated, vec!["Legacy config alias"]);
        assert_eq!(changes.removed, vec!["Old v0 receipt loader"]);
    }

    #[test]
    fn puts_unclassified_notes_in_other() {
        let changes = parse_release_notes("General notes\n- Updated documentation\n");

        assert_eq!(
            changes.other,
            vec!["General notes", "Updated documentation"]
        );
    }

    #[test]
    fn handles_empty_release_notes() {
        let changes = parse_release_notes("");

        assert!(changes.features.is_empty());
        assert!(changes.fixes.is_empty());
        assert!(changes.other.is_empty());
    }

    #[test]
    fn verifies_complete_version_ordering_matrix() {
        let cases = [
            ("0.1.0", "0.1.1", AuditStatus::UpdateAvailable),
            ("0.1.1", "0.1.0", AuditStatus::InstalledVersionNewer),
            ("0.1.1", "0.1.12", AuditStatus::UpdateAvailable),
            ("0.1.12", "0.1.11", AuditStatus::InstalledVersionNewer),
            ("0.1.12", "0.1.13", AuditStatus::UpdateAvailable),
            ("0.1.13", "0.1.12", AuditStatus::InstalledVersionNewer),
            ("0.1.12", "0.1.12", AuditStatus::UpToDate),
            ("0.1.12", "0.2.0", AuditStatus::UpdateAvailable),
            ("0.1.13", "0.2.0", AuditStatus::UpdateAvailable),
            ("0.2.0", "0.1.13", AuditStatus::InstalledVersionNewer),
            ("0.2.0", "0.2.0", AuditStatus::UpToDate),
            // Multi-digit components (must NOT use lexicographical comparison)
            ("0.9.9", "0.10.0", AuditStatus::UpdateAvailable),
            ("1.2.10", "1.2.9", AuditStatus::InstalledVersionNewer),
            // Prerelease ordering
            (
                "0.1.12-alpha.1",
                "0.1.12-beta.1",
                AuditStatus::UpdateAvailable,
            ),
            ("0.1.12-beta.1", "0.1.12", AuditStatus::UpdateAvailable),
            ("0.1.12", "0.1.12-rc.1", AuditStatus::InstalledVersionNewer),
            // Leading v / V normalization
            ("v0.1.11", "v0.1.12", AuditStatus::UpdateAvailable),
            ("V0.1.12", "0.1.12", AuditStatus::UpToDate),
            ("v0.1.13", "v0.1.12", AuditStatus::InstalledVersionNewer),
        ];

        for (installed, upstream, expected) in cases {
            let report = audit_package("opm", installed, Ok(Some(release(upstream)))).unwrap();
            assert_eq!(
                report.status, expected,
                "installed={installed} upstream={upstream}"
            );
        }

        // Invalid & malformed versions must be rejected.
        for bad in ["", "   ", "vv0.1.12", "release-1", "0.1", "1.2.3.4"] {
            assert!(
                audit_package("opm", bad, Ok(Some(release("0.1.12")))).is_err(),
                "Expected invalid installed version: {bad:?}"
            );
            assert!(
                audit_package("opm", "0.1.12", Ok(Some(release(bad)))).is_err(),
                "Expected invalid upstream version: {bad:?}"
            );
        }
    }
}
