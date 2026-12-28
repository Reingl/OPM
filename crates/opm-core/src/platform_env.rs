//! Shared platform, OS, architecture, and Termux environment detection.
//!
//! Consolidates host detection logic previously duplicated across `sys_pm.rs`
//! and `opm-cli/src/platform.rs` so every OPM subsystem agrees on the host.

use std::env;
use std::fs;

/// Structured snapshot of the host platform and environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformEnv {
    pub os: String,
    pub arch: String,
    pub is_termux: bool,
    pub os_release_id: Option<String>,
    pub prefix: Option<String>,
}

impl PlatformEnv {
    /// Detect the live host platform without executing external commands.
    pub fn detect_live() -> Self {
        let os = crate::host_os().to_string();
        let arch = crate::host_architecture().to_string();
        let prefix = env::var("PREFIX").ok().filter(|v| !v.is_empty());
        let termux_version_set = env::var_os("TERMUX_VERSION").is_some();
        let is_termux = is_termux_env(prefix.as_deref(), termux_version_set);
        let os_release_id = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| parse_os_release_id(&text));

        Self {
            os,
            arch,
            is_termux,
            os_release_id,
            prefix,
        }
    }

    /// True if this host is a supported primary OPM target.
    pub fn is_supported_target(&self) -> bool {
        is_supported_target(&self.os, &self.arch)
    }

    /// Normalized `<os>-<arch>` label matching release archive naming.
    pub fn target_id(&self) -> String {
        format!("{}-{}", self.os, self.arch)
    }

    /// Resolve the default command personality id (`termux`, `pacman`, `apt`, `dnf`, `apk`, `custom`).
    pub fn personality_id(&self) -> &'static str {
        resolve_personality_id(&self.os, self.is_termux, self.os_release_id.as_deref())
    }
}

/// Return true if environment indicators identify Termux on Android.
pub fn is_termux_env(prefix: Option<&str>, termux_version_set: bool) -> bool {
    termux_version_set || prefix.is_some_and(|p| p.contains("/com.termux/files/usr"))
}

/// Parse the `ID=` field from `/etc/os-release` content.
pub fn parse_os_release_id(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        line.strip_prefix("ID=")
            .map(|value| value.trim_matches('"').trim_matches('\'').to_lowercase())
            .filter(|v| !v.is_empty())
    })
}

/// Return true when `(os, arch)` is a primary supported OPM release target.
pub fn is_supported_target(os: &str, arch: &str) -> bool {
    matches!(os, "android" | "linux") && matches!(arch, "aarch64" | "x86_64")
}

/// Return true when `(os, arch)` is a recognized Linux/Android architecture for diagnostics
/// and platform reporting (even if prebuilt self-update binaries aren't published for it yet).
pub fn is_recognized_arch(arch: &str) -> bool {
    matches!(
        arch,
        "aarch64" | "x86_64" | "arm" | "armv7l" | "riscv64" | "ppc64le" | "s390x" | "x86"
    )
}

/// Resolve the default package-manager personality from normalized host evidence.
pub fn resolve_personality_id(
    os: &str,
    is_termux: bool,
    os_release_id: Option<&str>,
) -> &'static str {
    if is_termux {
        return "termux";
    }

    if os != "linux" {
        return "custom";
    }

    match os_release_id.unwrap_or_default() {
        "arch" | "manjaro" | "endeavouros" | "cachyos" | "artix" | "garuda" | "arcolinux" => {
            "pacman"
        }
        "debian" | "ubuntu" | "linuxmint" | "pop" | "kali" | "raspbian" | "zorin"
        | "elementary" | "devuan" | "mx" | "parrot" => "apt",
        "fedora" | "rhel" | "centos" | "rocky" | "almalinux" | "nobara" | "bazzite" => "dnf",
        "alpine" | "chimera" => "apk",
        _ => "custom",
    }
}

/// Human-friendly label for known Linux distro families outside the primary 4 backends.
pub fn describe_distro_family(os_release_id: Option<&str>) -> Option<&'static str> {
    match os_release_id.unwrap_or_default() {
        "void" => Some("Void Linux (xbps — configure via [sys.custom_backends])"),
        "nixos" => Some("NixOS (nix — configure via [sys.custom_backends])"),
        "opensuse" | "opensuse-tumbleweed" | "opensuse-leap" => {
            Some("openSUSE (zypper — configure via [sys.custom_backends])")
        }
        "gentoo" => Some("Gentoo (portage — configure via [sys.custom_backends])"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_termux_from_version_or_prefix() {
        assert!(is_termux_env(None, true));
        assert!(is_termux_env(
            Some("/data/data/com.termux/files/usr"),
            false
        ));
        assert!(!is_termux_env(Some("/usr"), false));
        assert!(!is_termux_env(None, false));
    }

    #[test]
    fn parses_os_release_id_with_quotes() {
        assert_eq!(
            parse_os_release_id("NAME=\"Ubuntu\"\nID=\"ubuntu\"\n"),
            Some("ubuntu".into())
        );
        assert_eq!(parse_os_release_id("ID=arch\n"), Some("arch".into()));
        assert_eq!(parse_os_release_id("ID='alpine'\n"), Some("alpine".into()));
        assert_eq!(parse_os_release_id("NAME=Unknown\n"), None);
    }

    #[test]
    fn validates_supported_targets() {
        assert!(is_supported_target("android", "aarch64"));
        assert!(is_supported_target("linux", "aarch64"));
        assert!(is_supported_target("linux", "x86_64"));
        assert!(!is_supported_target("windows", "x86_64"));
        assert!(!is_supported_target("linux", "riscv64"));
    }

    #[test]
    fn resolves_personalities_consistently() {
        assert_eq!(resolve_personality_id("android", true, None), "termux");
        assert_eq!(
            resolve_personality_id("linux", false, Some("arch")),
            "pacman"
        );
        assert_eq!(
            resolve_personality_id("linux", false, Some("ubuntu")),
            "apt"
        );
        assert_eq!(
            resolve_personality_id("linux", false, Some("fedora")),
            "dnf"
        );
        assert_eq!(
            resolve_personality_id("linux", false, Some("alpine")),
            "apk"
        );
        assert_eq!(
            resolve_personality_id("linux", false, Some("nixos")),
            "custom"
        );
    }
}
