use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const RECEIPT_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageReceipt {
    pub format_version: u32,
    pub package: ReceiptPackage,
    pub source: ReceiptSource,
    pub release: Option<ReceiptRelease>,
    #[serde(default)]
    pub source_build: Option<ReceiptSourceBuild>,
    pub platform: ReceiptPlatform,
    pub ownership: ReceiptOwnership,
    #[serde(default)]
    pub dependencies: ReceiptDependencies,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptPackage {
    pub name: String,
    pub version: String,
    pub installed_at: String,
    pub install_reason: InstallReason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallReason {
    Explicit,
    Automatic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptSource {
    pub provider: String,
    pub repository: String,
    pub reference: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptRelease {
    pub asset: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptSourceBuild {
    pub commit: String,

    #[serde(default)]
    pub branch: Option<String>,

    #[serde(default)]
    pub build_system: Option<String>,

    #[serde(default)]
    pub build_recipe_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptPlatform {
    pub os: String,
    pub architecture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptOwnership {
    pub files: Vec<OwnedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnedFile {
    pub path: String,
    pub sha256: Option<String>,
    pub file_type: OwnedFileType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnedFileType {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReceiptDependencies {
    #[serde(default)]
    pub runtime: Vec<String>,
    #[serde(default)]
    pub build: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
}

impl PackageReceipt {
    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != RECEIPT_FORMAT_VERSION {
            return Err(format!(
                "Unsupported receipt format version: {}",
                self.format_version
            ));
        }

        validate_name(&self.package.name)?;

        if self.package.version.trim().is_empty() {
            return Err("Package version cannot be empty".into());
        }

        if self.package.installed_at.trim().is_empty() {
            return Err("Installation date cannot be empty".into());
        }

        if self.source.provider.trim().is_empty() || self.source.repository.trim().is_empty() {
            return Err("Receipt source information is incomplete".into());
        }

        if let Some(release) = &self.release {
            if release.asset.trim().is_empty() {
                return Err("Release asset cannot be empty".into());
            }

            validate_sha256(&release.sha256)?;
        }

        if let Some(source_build) = &self.source_build {
            if !matches!(source_build.commit.len(), 40 | 64)
                || !source_build
                    .commit
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
            {
                return Err("Invalid source-build commit SHA".into());
            }

            if let Some(hash) = &source_build.build_recipe_hash {
                validate_sha256(hash)?;
            }
        }

        if self.platform.os.trim().is_empty() || self.platform.architecture.trim().is_empty() {
            return Err("Platform information is incomplete".into());
        }

        for file in &self.ownership.files {
            validate_owned_path(&file.path)?;

            if matches!(file.file_type, OwnedFileType::File) && file.sha256.is_none() {
                return Err(format!("Owned file '{}' has no SHA-256 hash", file.path));
            }

            if let Some(hash) = &file.sha256 {
                validate_sha256(hash)?;
            }
        }

        Ok(())
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;

        toml::to_string_pretty(self).map_err(|error| error.to_string())
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        let receipt: Self = toml::from_str(content).map_err(|error| error.to_string())?;

        receipt.validate()?;
        Ok(receipt)
    }
}

pub struct ReceiptStore {
    directory: PathBuf,
}

impl ReceiptStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub fn write(&self, receipt: &PackageReceipt) -> Result<PathBuf, String> {
        let content = receipt.to_toml()?;

        fs::create_dir_all(&self.directory).map_err(|error| error.to_string())?;

        let destination = self
            .directory
            .join(format!("{}.toml", receipt.package.name));

        let temporary = self.directory.join(format!(
            ".{}.{}.tmp",
            receipt.package.name,
            std::process::id()
        ));
        let mut created_temp = false;

        let result = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|error| error.to_string())?;
            created_temp = true;

            file.write_all(content.as_bytes())
                .map_err(|error| error.to_string())?;

            file.sync_all().map_err(|error| error.to_string())?;

            fs::rename(&temporary, &destination).map_err(|error| error.to_string())?;

            Ok(())
        })();

        if result.is_err() && created_temp {
            let _ = fs::remove_file(&temporary);
        }

        result?;
        Ok(destination)
    }

    pub fn read(&self, package_name: &str) -> Result<PackageReceipt, String> {
        validate_name(package_name)?;

        let path = self.directory.join(format!("{package_name}.toml"));

        let content = fs::read_to_string(path).map_err(|error| error.to_string())?;

        PackageReceipt::from_toml(&content)
    }

    pub fn list(&self) -> Result<Vec<String>, String> {
        let entries = fs::read_dir(&self.directory).map_err(|error| error.to_string())?;

        let mut names = Vec::new();

        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();

            if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
                if let Some(name) = path.file_stem().and_then(|n| n.to_str()) {
                    names.push(name.to_string());
                }
            }
        }

        names.sort();
        Ok(names)
    }
}

pub fn sha256_file(path: impl AsRef<Path>) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];

    loop {
        let count = file.read(&mut buffer).map_err(|error| error.to_string())?;

        if count == 0 {
            break;
        }

        hasher.update(&buffer[..count]);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || !name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
        })
    {
        return Err(format!("Invalid package name: {name}"));
    }

    Ok(())
}

fn validate_sha256(hash: &str) -> Result<(), String> {
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid SHA-256 hash".into());
    }

    Ok(())
}

fn validate_owned_path(path: &str) -> Result<(), String> {
    let path = Path::new(path);

    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err("Invalid owned file path".into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example_receipt() -> PackageReceipt {
        PackageReceipt {
            format_version: 1,
            package: ReceiptPackage {
                name: "hello".into(),
                version: "1.0.0".into(),
                installed_at: "2026-12-21T10:30:00Z".into(),
                install_reason: InstallReason::Explicit,
            },
            source: ReceiptSource {
                provider: "github".into(),
                repository: "Reingl/hello".into(),
                reference: Some("v1.0.0".into()),
            },
            release: Some(ReceiptRelease {
                asset: "hello-aarch64-linux".into(),
                sha256: "a".repeat(64),
            }),
            source_build: None,
            platform: ReceiptPlatform {
                os: "android".into(),
                architecture: "aarch64".into(),
            },
            ownership: ReceiptOwnership {
                files: vec![OwnedFile {
                    path: "bin/hello".into(),
                    sha256: Some("b".repeat(64)),
                    file_type: OwnedFileType::File,
                }],
            },
            dependencies: ReceiptDependencies::default(),
        }
    }

    #[test]
    fn serializes_and_parses_receipt() {
        let receipt = example_receipt();
        let content = receipt.to_toml().unwrap();
        let restored = PackageReceipt::from_toml(&content).unwrap();

        assert_eq!(restored.package.name, "hello");
        assert_eq!(restored.package.version, "1.0.0");
    }

    #[test]
    fn rejects_invalid_package_name() {
        let mut receipt = example_receipt();
        receipt.package.name = "../hello".into();

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn rejects_invalid_release_hash() {
        let mut receipt = example_receipt();
        receipt.release.as_mut().unwrap().sha256 = "invalid".into();

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn rejects_parent_directory_paths() {
        let mut receipt = example_receipt();
        receipt.ownership.files[0].path = "../../outside".into();

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn rejects_absolute_paths() {
        let mut receipt = example_receipt();
        receipt.ownership.files[0].path = "/system/bin/hello".into();

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn rejects_files_without_hashes() {
        let mut receipt = example_receipt();
        receipt.ownership.files[0].sha256 = None;

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn rejects_unknown_format_version() {
        let mut receipt = example_receipt();
        receipt.format_version = 999;

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn writes_and_reads_receipt() {
        let directory =
            std::env::temp_dir().join(format!("opm-receipt-test-{}", std::process::id()));

        let _ = fs::remove_dir_all(&directory);

        let store = ReceiptStore::new(&directory);
        store.write(&example_receipt()).unwrap();

        let restored = store.read("hello").unwrap();

        assert_eq!(restored.package.name, "hello");
        assert_eq!(store.list().unwrap(), vec!["hello"]);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn calculates_sha256_of_file() {
        let path = std::env::temp_dir().join(format!("opm-hash-test-{}", std::process::id()));

        fs::write(&path, b"hello world").unwrap();

        let hash = sha256_file(&path).unwrap();

        assert_eq!(
            hash,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_source_build_metadata() {
        let mut receipt = example_receipt();

        receipt.source_build = Some(ReceiptSourceBuild {
            commit: "a".repeat(40),
            branch: Some("main".into()),
            build_system: Some("cargo".into()),
            build_recipe_hash: Some("b".repeat(64)),
        });

        assert!(receipt.validate().is_ok());

        let content = receipt.to_toml().unwrap();
        let restored = PackageReceipt::from_toml(&content).unwrap();

        assert_eq!(
            restored.source_build.unwrap().branch.as_deref(),
            Some("main")
        );
    }

    #[test]
    fn rejects_invalid_source_build_commit() {
        let mut receipt = example_receipt();

        receipt.source_build = Some(ReceiptSourceBuild {
            commit: "not-a-commit".into(),
            branch: Some("main".into()),
            build_system: None,
            build_recipe_hash: None,
        });

        assert!(receipt.validate().is_err());
    }

    #[test]
    fn accepts_old_receipts_without_source_build_metadata() {
        let receipt = example_receipt();
        let content = receipt.to_toml().unwrap();

        let restored = PackageReceipt::from_toml(&content).unwrap();

        assert!(restored.source_build.is_none());
    }
}
