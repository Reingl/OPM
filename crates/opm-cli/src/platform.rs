use opm_config::OpmConfig;
use opm_core::platform_env::PlatformEnv;
#[cfg(test)]
use opm_core::platform_env::resolve_personality_id;

pub fn detect_personality(config: &OpmConfig) -> String {
    let configured = &config.interface.personality;

    // An explicitly selected personality always takes priority.
    if configured != "auto" {
        return configured.clone();
    }

    if !config.interface.auto_detect {
        return "custom".to_string();
    }

    PlatformEnv::detect_live().personality_id().to_string()
}

#[cfg(test)]
fn resolve_personality(host_os: &str, is_termux: bool, os_release: &str) -> String {
    let distro = opm_core::platform_env::parse_os_release_id(os_release);
    resolve_personality_id(host_os, is_termux, distro.as_deref()).to_string()
}

#[cfg(test)]
mod tests {
    use super::resolve_personality;

    #[test]
    fn detects_termux() {
        assert_eq!(resolve_personality("android", true, ""), "termux");
    }

    #[test]
    fn detects_arch() {
        assert_eq!(resolve_personality("linux", false, "ID=arch"), "pacman");
    }

    #[test]
    fn detects_ubuntu() {
        assert_eq!(resolve_personality("linux", false, "ID=ubuntu"), "apt");
    }

    #[test]
    fn detects_fedora() {
        assert_eq!(resolve_personality("linux", false, "ID=fedora"), "dnf");
    }

    #[test]
    fn detects_alpine() {
        assert_eq!(resolve_personality("linux", false, "ID=alpine"), "apk");
    }

    #[test]
    fn unknown_distro_uses_custom() {
        assert_eq!(resolve_personality("linux", false, "ID=unknown"), "custom");
    }
}
