use opm_config::OpmConfig;
use std::env;
use std::fs;

pub fn detect_personality(config: &OpmConfig) -> String {
    let configured = &config.interface.personality;

    // An explicitly selected personality always takes priority.
    if configured != "auto" {
        return configured.clone();
    }

    if !config.interface.auto_detect {
        return "custom".to_string();
    }

    let prefix = env::var("PREFIX").unwrap_or_default();
    let is_termux =
        env::var_os("TERMUX_VERSION").is_some() || prefix.contains("/com.termux/files/usr");

    let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();

    resolve_personality(&std::env::consts::OS, is_termux, &os_release)
}

fn resolve_personality(host_os: &str, is_termux: bool, os_release: &str) -> String {
    if is_termux {
        return "termux".to_string();
    }

    if host_os != "linux" {
        return "custom".to_string();
    }

    let distro = os_release
        .lines()
        .find_map(|line| {
            line.strip_prefix("ID=")
                .map(|value| value.trim_matches('"').to_lowercase())
        })
        .unwrap_or_default();

    match distro.as_str() {
        "arch" | "manjaro" | "endeavouros" => "pacman",
        "debian" | "ubuntu" | "linuxmint" | "pop" => "apt",
        "fedora" | "rhel" | "centos" => "dnf",
        "alpine" => "apk",
        _ => "custom",
    }
    .to_string()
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
