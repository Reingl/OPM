use semver::Version;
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
    pub package: PackageInfo,

    #[serde(default)]
    pub platform: PlatformInfo,

    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PlatformInfo {
    #[serde(default)]
    pub architecture: Vec<String>,

    #[serde(default)]
    pub os: Vec<String>,
}

pub fn parse_manifest(content: &str) -> Result<PackageManifest, toml::de::Error> {
    toml::from_str(content)
}

impl PackageManifest {
    pub fn validate(&self) -> Result<(), String> {
        let name = &self.package.name;

        if name.is_empty() {
            return Err("Package name cannot be empty".into());
        }

        if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err("Package name contains invalid characters".into());
        }

        Version::parse(&self.package.version)
            .map_err(|_| "Invalid semantic version".to_string())?;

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
[package]
name = "hello"
version = "1.0.0"
description = "Test application"

[platform]
architecture = ["aarch64", "x86_64"]
os = ["linux", "android"]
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
    }

    #[test]
    fn validates_manifest() {
        let manifest = parse_manifest(MANIFEST).unwrap();

        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_version() {
        let content = r#"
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
[package]
name = "Hello World"
version = "1.0.0"
"#;

        let manifest = parse_manifest(content).unwrap();

        assert!(manifest.validate().is_err());
    }
}
