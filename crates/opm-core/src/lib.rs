pub mod download_history;
pub mod error;
pub mod paths;
use crate::lifecycle::LifecycleInfo;
pub mod audio_assets;
pub mod audit;
pub mod changelog;
pub mod dependency;
pub mod diagnostics;
pub mod download;
pub mod github_search;
pub mod ide;
pub mod installed;
pub mod lifecycle;
pub mod package_archive;
pub mod package_manager;
pub mod personality;
pub mod platform_env;
pub mod providers;
pub mod receipts;
pub mod repo_analysis;
pub mod repository;
pub mod runtime_assets;
pub mod self_update;
pub mod sys_pm;
pub mod sysinfo;
pub mod unified_install;
pub use semver;
use semver::{Version, VersionReq};
use serde::Deserialize;
use std::collections::BTreeMap;

pub fn host_architecture() -> &'static str {
    std::env::consts::ARCH
}

pub fn host_os() -> &'static str {
    std::env::consts::OS
}

#[derive(Debug, Deserialize)]
pub struct PackageManifest {
    pub format_version: u32,
    pub package: PackageInfo,

    #[serde(default)]
    pub platform: PlatformInfo,

    #[serde(default)]
    pub dependencies: DependencyInfo,

    pub publisher: Option<PublisherInfo>,
    #[serde(default)]
    pub lifecycle: LifecycleInfo,
}

#[derive(Debug, Default, Deserialize)]
pub struct DependencyInfo {
    #[serde(default, flatten)]
    pub legacy: BTreeMap<String, String>,

    #[serde(default)]
    pub runtime: BTreeMap<String, String>,

    #[serde(default)]
    pub build: BTreeMap<String, String>,

    #[serde(default)]
    pub optional: BTreeMap<String, String>,
}

impl DependencyInfo {
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.legacy
            .iter()
            .chain(self.runtime.iter())
            .chain(self.build.iter())
            .chain(self.optional.iter())
    }

    pub fn len(&self) -> usize {
        self.legacy.len() + self.runtime.len() + self.build.len() + self.optional.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub license: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PlatformInfo {
    #[serde(default)]
    pub architecture: Vec<String>,

    #[serde(default)]
    pub os: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublisherInfo {
    pub name: String,
    pub url: Option<String>,
}

pub fn parse_manifest(content: &str) -> Result<PackageManifest, toml::de::Error> {
    toml::from_str(content)
}

fn validate_package_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Package name cannot be empty".into());
    }

    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(format!("Invalid package name: {name}"));
    }

    Ok(())
}

impl PackageManifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != 1 {
            return Err(format!(
                "Unsupported package format version: {}",
                self.format_version
            ));
        }

        validate_package_name(&self.package.name)?;

        Version::parse(&self.package.version)
            .map_err(|_| "Invalid semantic version".to_string())?;

        if let Some(license) = &self.package.license {
            if license.trim().is_empty() {
                return Err("Package license cannot be empty".into());
            }
        }

        if let Some(publisher) = &self.publisher {
            if publisher.name.trim().is_empty() {
                return Err("Publisher name cannot be empty".into());
            }
        }

        for (name, requirement) in self.dependencies.iter() {
            validate_package_name(name)?;

            VersionReq::parse(requirement)
                .map_err(|_| format!("Invalid version requirement for dependency '{name}'"))?;
        }

        if self
            .platform
            .architecture
            .iter()
            .any(|a| !matches!(a.as_str(), "aarch64" | "x86_64"))
        {
            return Err("Unsupported architecture in manifest".into());
        }

        if self
            .platform
            .os
            .iter()
            .any(|os| !matches!(os.as_str(), "linux" | "android" | "windows" | "macos"))
        {
            return Err("Unsupported operating system in manifest".into());
        }

        Ok(())
    }

    pub fn supports_host(&self) -> bool {
        let architecture = &self.platform.architecture;
        let operating_system = &self.platform.os;

        (architecture.is_empty() || architecture.iter().any(|a| a == host_architecture()))
            && (operating_system.is_empty() || operating_system.iter().any(|os| os == host_os()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
format_version = 1

[package]
name = "hello"
version = "1.0.0"
description = "Test application"
license = "MIT"

[platform]
architecture = ["aarch64", "x86_64"]
os = ["linux", "android"]

[dependencies]
serde = "^1.0"

[publisher]
name = "OPM Test Publisher"
url = "https://example.com"
"#;

    #[test]
    fn detects_architecture() {
        assert!(!host_architecture().is_empty());
    }

    #[test]
    fn detects_operating_system() {
        assert!(!host_os().is_empty());
    }

    #[test]
    fn parses_manifest() {
        let manifest = parse_manifest(MANIFEST).unwrap();

        assert_eq!(manifest.package.name, "hello");
        assert_eq!(manifest.package.version, "1.0.0");
        assert_eq!(manifest.format_version, 1);
    }

    #[test]
    fn validates_manifest() {
        let manifest = parse_manifest(MANIFEST).unwrap();

        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_version() {
        let content = r#"
format_version = 1

[package]
name = "hello"
version = "not-a-version"
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }

    #[test]
    fn rejects_invalid_package_name() {
        let content = r#"
format_version = 1

[package]
name = "Hello World"
version = "1.0.0"
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }

    #[test]
    fn rejects_unsupported_format_version() {
        let content = r#"
format_version = 99

[package]
name = "hello"
version = "1.0.0"
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }

    #[test]
    fn rejects_invalid_dependency_requirement() {
        let content = r#"
format_version = 1

[package]
name = "hello"
version = "1.0.0"

[dependencies]
serde = "not-a-version"
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }

    #[test]
    fn accepts_valid_dependency_requirement() {
        let manifest = parse_manifest(MANIFEST).unwrap();

        assert!(manifest.validate().is_ok());
        assert_eq!(manifest.dependencies.len(), 1);
    }

    #[test]
    fn rejects_empty_publisher_name() {
        let content = r#"
format_version = 1

[package]
name = "hello"
version = "1.0.0"

[publisher]
name = ""
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }
}
