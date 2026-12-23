use crate::PackageManifest;
use semver::Version;
use serde::{Deserialize, Serialize};

const CHANGELOG_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageChangelog {
    pub format_version: u32,
    pub package: String,
    pub version: String,
    pub summary: String,
    pub changes: ChangelogChanges,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangelogChanges {
    pub features: Vec<String>,
    pub fixes: Vec<String>,
    pub improvements: Vec<String>,
    pub breaking_changes: Vec<String>,
    pub security: Vec<String>,
    pub deprecated: Vec<String>,
    pub removed: Vec<String>,
    pub other: Vec<String>,
}

impl PackageChangelog {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != CHANGELOG_FORMAT_VERSION {
            return Err(format!(
                "Unsupported changelog format version: {}",
                self.format_version
            ));
        }

        if self.package.is_empty()
            || !self
                .package
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err(format!("Invalid package name: {}", self.package));
        }

        Version::parse(&self.version)
            .map_err(|_| "Invalid changelog semantic version".to_string())?;

        if self.summary.trim().is_empty() {
            return Err("Changelog summary cannot be empty".into());
        }

        let categories = [
            ("features", &self.changes.features),
            ("fixes", &self.changes.fixes),
            ("improvements", &self.changes.improvements),
            ("breaking_changes", &self.changes.breaking_changes),
            ("security", &self.changes.security),
            ("deprecated", &self.changes.deprecated),
            ("removed", &self.changes.removed),
            ("other", &self.changes.other),
        ];

        for (category, entries) in categories {
            for entry in entries {
                if entry.trim().is_empty() {
                    return Err(format!(
                        "Changelog category '{category}' contains an empty entry"
                    ));
                }
            }
        }

        Ok(())
    }

    pub fn validate_for_manifest(&self, manifest: &PackageManifest) -> Result<(), String> {
        self.validate()?;
        manifest.validate()?;

        if self.package != manifest.package.name {
            return Err(format!(
                "Changelog package '{}' does not match manifest package '{}'",
                self.package, manifest.package.name
            ));
        }

        if self.version != manifest.package.version {
            return Err(format!(
                "Changelog version '{}' does not match manifest version '{}'",
                self.version, manifest.package.version
            ));
        }

        Ok(())
    }

    pub fn to_markdown(&self) -> String {
        let mut markdown = format!(
            "# {} {}\n\n{}\n",
            self.package,
            self.version,
            self.summary.trim()
        );

        let categories: [(&str, &[String]); 8] = [
            ("Features", &self.changes.features),
            ("Fixes", &self.changes.fixes),
            ("Improvements", &self.changes.improvements),
            ("Breaking Changes", &self.changes.breaking_changes),
            ("Security", &self.changes.security),
            ("Deprecated", &self.changes.deprecated),
            ("Removed", &self.changes.removed),
            ("Other", &self.changes.other),
        ];

        for (title, entries) in categories {
            if entries.is_empty() {
                continue;
            }

            markdown.push_str(&format!("\n## {title}\n\n"));
            for entry in entries {
                markdown.push_str(&format!("- {}\n", entry.trim()));
            }
        }

        markdown
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|error| error.to_string())
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        let changelog: Self = toml::from_str(content).map_err(|error| error.to_string())?;
        changelog.validate()?;
        Ok(changelog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PackageInfo;

    fn example_changelog() -> PackageChangelog {
        PackageChangelog {
            format_version: 1,
            package: "hello".into(),
            version: "1.1.0".into(),
            summary: "Adds configuration support and fixes installation.".into(),
            changes: ChangelogChanges {
                features: vec!["Added configuration profiles.".into()],
                fixes: vec!["Fixed installation on Android.".into()],
                improvements: vec!["Reduced startup time.".into()],
                breaking_changes: vec![],
                security: vec![],
                deprecated: vec![],
                removed: vec![],
                other: vec![],
            },
        }
    }

    fn example_manifest() -> PackageManifest {
        PackageManifest {
            format_version: 1,
            package: PackageInfo {
                name: "hello".into(),
                version: "1.1.0".into(),
                description: Some("Example package".into()),
                license: Some("MIT".into()),
            },
            platform: Default::default(),
            dependencies: Default::default(),
            publisher: None,
            lifecycle: Default::default(),
        }
    }

    #[test]
    fn validates_changelog() {
        assert!(example_changelog().validate().is_ok());
    }

    #[test]
    fn validates_changelog_against_manifest() {
        assert!(
            example_changelog()
                .validate_for_manifest(&example_manifest())
                .is_ok()
        );
    }

    #[test]
    fn rejects_manifest_package_mismatch() {
        let mut manifest = example_manifest();
        manifest.package.name = "different-package".into();

        assert!(
            example_changelog()
                .validate_for_manifest(&manifest)
                .is_err()
        );
    }

    #[test]
    fn rejects_manifest_version_mismatch() {
        let mut manifest = example_manifest();
        manifest.package.version = "2.0.0".into();

        assert!(
            example_changelog()
                .validate_for_manifest(&manifest)
                .is_err()
        );
    }

    #[test]
    fn serializes_and_parses_changelog() {
        let changelog = example_changelog();
        let content = changelog.to_toml().unwrap();
        let restored = PackageChangelog::from_toml(&content).unwrap();

        assert_eq!(restored.package, "hello");
        assert_eq!(restored.version, "1.1.0");
        assert_eq!(restored.changes.features.len(), 1);
    }

    #[test]
    fn rejects_missing_required_category() {
        let content = r#"
format_version = 1
package = "hello"
version = "1.1.0"
summary = "Test release"

[changes]
features = []
fixes = []
improvements = []
breaking_changes = []
security = []
deprecated = []
removed = []
"#;

        assert!(PackageChangelog::from_toml(content).is_err());
    }

    #[test]
    fn allows_explicitly_empty_categories() {
        let changelog = example_changelog();

        assert!(changelog.changes.security.is_empty());
        assert!(changelog.changes.removed.is_empty());
        assert!(changelog.validate().is_ok());
    }

    #[test]
    fn rejects_empty_change_entries() {
        let mut changelog = example_changelog();
        changelog.changes.fixes.push("   ".into());

        assert!(changelog.validate().is_err());
    }

    #[test]
    fn rejects_invalid_version() {
        let mut changelog = example_changelog();
        changelog.version = "not-a-version".into();

        assert!(changelog.validate().is_err());
    }

    #[test]
    fn rejects_empty_summary() {
        let mut changelog = example_changelog();
        changelog.summary = "   ".into();

        assert!(changelog.validate().is_err());
    }
}
