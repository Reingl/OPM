use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct OpmConfig {
    pub format_version: u32,
    pub interface: InterfaceConfig,
    pub commands: BTreeMap<String, String>,
    pub shortcuts: BTreeMap<String, String>,
    pub github: GithubConfig,
    pub security: SecurityConfig,
    pub build: BuildConfig,
    pub helper: HelperConfig,
    pub tui: TuiConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct InterfaceConfig {
    pub personality: String,
    pub auto_detect: bool,
    pub default_mode: String,
    pub learning_mode: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GithubConfig {
    pub enabled: bool,
    pub prefer_releases: bool,
    pub source_fallback: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub hash_algorithm: String,
    pub verify_checksums: bool,
    pub verify_signatures: bool,
    pub strict_platform_check: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct BuildConfig {
    pub default_system: String,
    pub parallel: bool,
    pub prefer_prebuilt: bool,
    pub allow_cross_compilation: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct HelperConfig {
    pub explain_commands: bool,
    pub confirm_destructive_actions: bool,
    pub show_compatibility_details: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    pub enabled: bool,
    pub mouse_support: bool,
}

impl Default for OpmConfig {
    fn default() -> Self {
        Self {
            format_version: 1,
            interface: InterfaceConfig::default(),
            commands: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
            github: GithubConfig::default(),
            security: SecurityConfig::default(),
            build: BuildConfig::default(),
            helper: HelperConfig::default(),
            tui: TuiConfig::default(),
        }
    }
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            personality: "auto".into(),
            auto_detect: true,
            default_mode: "cli".into(),
            learning_mode: false,
        }
    }
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            prefer_releases: true,
            source_fallback: true,
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            hash_algorithm: "sha256".into(),
            verify_checksums: true,
            verify_signatures: true,
            strict_platform_check: true,
        }
    }
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            default_system: "auto".into(),
            parallel: true,
            prefer_prebuilt: true,
            allow_cross_compilation: false,
        }
    }
}

impl Default for HelperConfig {
    fn default() -> Self {
        Self {
            explain_commands: true,
            confirm_destructive_actions: true,
            show_compatibility_details: true,
        }
    }
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mouse_support: true,
        }
    }
}

impl OpmConfig {
    pub fn parse(content: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(content).map_err(|error| error.to_string())?;

        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.format_version != 1 {
            return Err(format!(
                "Unsupported configuration format version: {}",
                self.format_version
            ));
        }

        let personalities = ["auto", "pacman", "apt", "dnf", "apk", "termux", "custom"];

        if !personalities.contains(&self.interface.personality.as_str()) {
            return Err(format!(
                "Unknown command personality: {}",
                self.interface.personality
            ));
        }

        let modes = ["cli", "helper", "tui"];

        if !modes.contains(&self.interface.default_mode.as_str()) {
            return Err(format!(
                "Unknown interface mode: {}",
                self.interface.default_mode
            ));
        }

        if self.security.hash_algorithm != "sha256" {
            return Err("Only SHA-256 is currently supported".into());
        }

        for (name, command) in &self.commands {
            if name.trim().is_empty() || command.trim().is_empty() {
                return Err("Command names and mappings cannot be empty".into());
            }
        }

        for (shortcut, operation) in &self.shortcuts {
            if shortcut.trim().is_empty() || operation.trim().is_empty() {
                return Err("Shortcuts and their operations cannot be empty".into());
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_default_configuration() {
        let config = OpmConfig::default();

        assert_eq!(config.format_version, 1);
        assert_eq!(config.security.hash_algorithm, "sha256");
        assert!(config.security.strict_platform_check);
    }

    #[test]
    fn parses_custom_configuration() {
        let content = r#"
format_version = 1

[interface]
personality = "pacman"
default_mode = "helper"
learning_mode = true

[commands]
install = "-S"
remove = "-R"

[shortcuts]
s = "sync"
f = "fetch"

[security]
hash_algorithm = "sha256"
strict_platform_check = true
"#;

        let config = OpmConfig::parse(content).unwrap();

        assert_eq!(config.interface.personality, "pacman");
        assert_eq!(config.interface.default_mode, "helper");
        assert_eq!(config.commands["install"], "-S");
        assert_eq!(config.shortcuts["s"], "sync");
    }

    #[test]
    fn rejects_unknown_personality() {
        let content = r#"
[interface]
personality = "unknown"
"#;

        assert!(OpmConfig::parse(content).is_err());
    }

    #[test]
    fn rejects_unknown_interface_mode() {
        let content = r#"
[interface]
default_mode = "unknown"
"#;

        assert!(OpmConfig::parse(content).is_err());
    }

    #[test]
    fn rejects_unsupported_hash_algorithm() {
        let content = r#"
[security]
hash_algorithm = "sha1"
"#;

        assert!(OpmConfig::parse(content).is_err());
    }

    #[test]
    fn rejects_empty_command_mapping() {
        let content = r#"
[commands]
install = ""
"#;

        assert!(OpmConfig::parse(content).is_err());
    }

    #[test]
    fn rejects_invalid_format_version() {
        let content = r#"
format_version = 99
"#;

        assert!(OpmConfig::parse(content).is_err());
    }
}
