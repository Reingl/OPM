use crate::{DependencyInfo, PackageManifest};
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyKind {
    Runtime,
    Build,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackage {
    pub name: String,
    pub version: Version,
    pub explicitly_installed: bool,
    pub protected: bool,
    pub externally_managed: bool,
    pub required_by: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDependency {
    pub name: String,
    pub required_version: String,
    pub kind: DependencyKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DependencyResolution {
    pub satisfied: Vec<ResolvedDependency>,
    pub missing: Vec<ResolvedDependency>,
    pub incompatible: Vec<ResolvedDependency>,
}

impl DependencyResolution {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty() && self.incompatible.is_empty()
    }
}

pub struct DependencyResolver;

impl DependencyResolver {
    pub fn resolve(
        manifest: &PackageManifest,
        installed: &BTreeMap<String, InstalledPackage>,
        include_build: bool,
    ) -> Result<DependencyResolution, String> {
        let mut result = DependencyResolution::default();

        Self::resolve_map(
            &manifest.dependencies.legacy,
            DependencyKind::Runtime,
            installed,
            &mut result,
        )?;

        Self::resolve_map(
            &manifest.dependencies.runtime,
            DependencyKind::Runtime,
            installed,
            &mut result,
        )?;

        if include_build {
            Self::resolve_map(
                &manifest.dependencies.build,
                DependencyKind::Build,
                installed,
                &mut result,
            )?;
        }

        Ok(result)
    }

    fn resolve_map(
        requirements: &BTreeMap<String, String>,
        kind: DependencyKind,
        installed: &BTreeMap<String, InstalledPackage>,
        result: &mut DependencyResolution,
    ) -> Result<(), String> {
        for (name, requirement) in requirements {
            let version_req = VersionReq::parse(requirement)
                .map_err(|_| format!("Invalid version requirement for '{name}'"))?;

            let dependency = ResolvedDependency {
                name: name.clone(),
                required_version: requirement.clone(),
                kind,
            };

            match installed.get(name) {
                None => result.missing.push(dependency),
                Some(package) if version_req.matches(&package.version) => {
                    result.satisfied.push(dependency);
                }
                Some(_) => result.incompatible.push(dependency),
            }
        }

        Ok(())
    }
}

/// Finds OPM-managed dependencies that may become unnecessary when
/// `removed_package` is uninstalled.
///
/// This only identifies candidates. It does not uninstall anything.
pub fn find_cleanup_candidates(
    installed: &BTreeMap<String, InstalledPackage>,
    removed_package: &str,
) -> Vec<String> {
    installed
        .iter()
        .filter_map(|(name, package)| {
            let has_other_dependents = package
                .required_by
                .iter()
                .any(|dependent| dependent != removed_package);

            let can_remove = !has_other_dependents
                && !package.explicitly_installed
                && !package.protected
                && !package.externally_managed;

            can_remove.then(|| name.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_manifest;

    fn manifest() -> PackageManifest {
        parse_manifest(
            r#"
format_version = 1

[package]
name = "example"
version = "1.0.0"

[dependencies]
legacy-lib = "^1.0"

[dependencies.runtime]
runtime-lib = "^2.0"

[dependencies.build]
compiler = "^1.0"

[dependencies.optional]
extra = "^3.0"
"#,
        )
        .unwrap()
    }

    fn installed(name: &str, version: &str) -> InstalledPackage {
        InstalledPackage {
            name: name.into(),
            version: Version::parse(version).unwrap(),
            explicitly_installed: false,
            protected: false,
            externally_managed: false,
            required_by: BTreeSet::new(),
        }
    }

    #[test]
    fn resolves_legacy_and_runtime_dependencies() {
        let mut packages = BTreeMap::new();
        packages.insert("legacy-lib".into(), installed("legacy-lib", "1.2.0"));
        packages.insert("runtime-lib".into(), installed("runtime-lib", "2.1.0"));

        let result = DependencyResolver::resolve(&manifest(), &packages, false).unwrap();

        assert_eq!(result.satisfied.len(), 2);
        assert!(result.missing.is_empty());
        assert!(result.incompatible.is_empty());
    }

    #[test]
    fn identifies_missing_dependencies() {
        let result = DependencyResolver::resolve(&manifest(), &BTreeMap::new(), false).unwrap();

        assert_eq!(result.missing.len(), 2);
        assert!(!result.is_complete());
    }

    #[test]
    fn identifies_incompatible_versions() {
        let mut packages = BTreeMap::new();
        packages.insert("runtime-lib".into(), installed("runtime-lib", "1.0.0"));

        let result = DependencyResolver::resolve(&manifest(), &packages, false).unwrap();

        assert_eq!(result.incompatible.len(), 1);
        assert_eq!(result.incompatible[0].name, "runtime-lib");
    }

    #[test]
    fn includes_build_dependencies_only_when_requested() {
        let result = DependencyResolver::resolve(&manifest(), &BTreeMap::new(), false).unwrap();

        assert!(
            result
                .missing
                .iter()
                .all(|item| item.kind == DependencyKind::Runtime)
        );

        let build_result =
            DependencyResolver::resolve(&manifest(), &BTreeMap::new(), true).unwrap();

        assert!(
            build_result
                .missing
                .iter()
                .any(|item| { item.name == "compiler" && item.kind == DependencyKind::Build })
        );
    }

    #[test]
    fn does_not_resolve_optional_dependencies_automatically() {
        let result = DependencyResolver::resolve(&manifest(), &BTreeMap::new(), true).unwrap();

        assert!(!result.missing.iter().any(|item| item.name == "extra"));
    }

    #[test]
    fn cleanup_keeps_shared_dependencies() {
        let mut shared = installed("shared-lib", "1.0.0");
        shared.required_by.insert("example".into());
        shared.required_by.insert("another-app".into());

        let packages = BTreeMap::from([("shared-lib".into(), shared)]);

        assert!(find_cleanup_candidates(&packages, "example").is_empty());
    }

    #[test]
    fn cleanup_finds_unused_automatic_dependencies() {
        let mut dependency = installed("unused-lib", "1.0.0");
        dependency.required_by.insert("example".into());

        let packages = BTreeMap::from([("unused-lib".into(), dependency)]);

        assert_eq!(
            find_cleanup_candidates(&packages, "example"),
            vec!["unused-lib"]
        );
    }

    #[test]
    fn cleanup_preserves_explicitly_installed_packages() {
        let mut dependency = installed("user-lib", "1.0.0");
        dependency.explicitly_installed = true;
        dependency.required_by.insert("example".into());

        let packages = BTreeMap::from([("user-lib".into(), dependency)]);

        assert!(find_cleanup_candidates(&packages, "example").is_empty());
    }

    #[test]
    fn cleanup_preserves_protected_packages() {
        let mut dependency = installed("protected-lib", "1.0.0");
        dependency.protected = true;
        dependency.required_by.insert("example".into());

        let packages = BTreeMap::from([("protected-lib".into(), dependency)]);

        assert!(find_cleanup_candidates(&packages, "example").is_empty());
    }

    #[test]
    fn cleanup_preserves_external_packages() {
        let mut dependency = installed("external-lib", "1.0.0");
        dependency.externally_managed = true;
        dependency.required_by.insert("example".into());

        let packages = BTreeMap::from([("external-lib".into(), dependency)]);

        assert!(find_cleanup_candidates(&packages, "example").is_empty());
    }
}
