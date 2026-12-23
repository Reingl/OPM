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
    pub ui: UiConfig,
    pub install: InstallConfig,
    pub audio: AudioConfig,
    pub sys: SysConfig,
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
pub struct UiConfig {
    pub adaptive_progress_color: bool,
    pub animation: bool,
    pub reduced_motion: bool,
    pub theme: String,
    pub progress_style: String,
    pub unicode: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct InstallConfig {
    pub default_root: Option<String>,
    pub confirm_warnings: bool,
    pub allow_source_build: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub enabled: bool,
    pub master_volume: u8,
    pub progress_blips: bool,
    pub charging_layer: bool,
    pub waiting_ambience: bool,
    pub stage_sounds: bool,
    pub completion_sound: bool,
    pub error_sounds: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            master_volume: 100,
            progress_blips: false,
            charging_layer: false,
            waiting_ambience: true,
            stage_sounds: true,
            completion_sound: true,
            error_sounds: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SysConfig {
    /// Active native package manager backend: "auto", "pkg", "apt", "pacman", "dnf", "apk",
    /// or a name defined in `sys.custom_backends`.
    pub backend: String,
    /// Privilege escalation helper when running privileged ops as non-root: "auto", "sudo", "doas", or "none".
    pub privilege_helper: String,
    /// Optional user-defined native system package manager backends.
    pub custom_backends: BTreeMap<String, CustomBackendConfig>,
}

impl Default for SysConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            privilege_helper: "auto".into(),
            custom_backends: BTreeMap::new(),
        }
    }
}

/// User-defined native package manager backend definition.
///
/// Arguments are passed directly via argv (never interpolated into a shell).
/// Use `{package}` as a standalone argument token (or inside an arg) where the package name belongs.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CustomBackendConfig {
    pub executable: String,
    pub needs_privileges: bool,
    pub search: Vec<String>,
    pub info: Vec<String>,
    pub install: Vec<String>,
    pub remove: Vec<String>,
    pub update: Vec<String>,
    pub upgrade: Vec<String>,
    pub list: Vec<String>,
    pub clean: Vec<String>,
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
            ui: UiConfig::default(),
            install: InstallConfig::default(),
            audio: AudioConfig::default(),
            sys: SysConfig::default(),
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

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            adaptive_progress_color: false,
            animation: true,
            reduced_motion: false,
            theme: "console".into(),
            progress_style: "bar".into(),
            unicode: "auto".into(),
        }
    }
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            default_root: None,
            confirm_warnings: true,
            allow_source_build: false,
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

    /// Parse configuration while returning non-fatal warnings and applying safe fallbacks
    /// for unrecognized cosmetic settings.
    pub fn parse_with_warnings(content: &str) -> Result<(Self, Vec<String>), String> {
        let mut config: Self = toml::from_str(content).map_err(|error| error.to_string())?;
        let warnings = config.validate_with_warnings()?;
        Ok((config, warnings))
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut clone = self.clone();
        clone.validate_strict()
    }

    fn validate_strict(&mut self) -> Result<(), String> {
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

        if self.audio.master_volume > 150 {
            return Err("Audio master_volume must be between 0 and 150".into());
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

        validate_sys_config(&self.sys)?;

        Ok(())
    }

    /// Validate security/schema strictly and emit warnings + safe fallbacks for cosmetic options.
    pub fn validate_with_warnings(&mut self) -> Result<Vec<String>, String> {
        self.validate_strict()?;
        let mut warnings = Vec::new();

        let themes = ["console", "minimal", "mono"];
        if !themes.contains(&self.ui.theme.as_str()) {
            warnings.push(format!(
                "Unknown ui.theme '{}'; falling back to 'console'.",
                self.ui.theme
            ));
            self.ui.theme = "console".into();
        }

        let styles = ["bar", "blocks", "compact"];
        if !styles.contains(&self.ui.progress_style.as_str()) {
            warnings.push(format!(
                "Unknown ui.progress_style '{}'; falling back to 'bar'.",
                self.ui.progress_style
            ));
            self.ui.progress_style = "bar".into();
        }

        let unicode_modes = ["auto", "always", "never"];
        if !unicode_modes.contains(&self.ui.unicode.as_str()) {
            warnings.push(format!(
                "Unknown ui.unicode '{}'; falling back to 'auto'.",
                self.ui.unicode
            ));
            self.ui.unicode = "auto".into();
        }

        if let Some(root) = &self.install.default_root {
            if root.trim().is_empty() {
                warnings.push("install.default_root is empty; ignoring.".into());
                self.install.default_root = None;
            }
        }

        Ok(warnings)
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
        assert!(config.ui.animation);
        assert!(!config.ui.reduced_motion);
        assert_eq!(config.ui.theme, "console");
        assert!(config.install.confirm_warnings);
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

[ui]
animation = false
reduced_motion = true
theme = "minimal"
progress_style = "blocks"
unicode = "never"

[install]
default_root = "/tmp/opm-root"
confirm_warnings = true
allow_source_build = false
"#;

        let config = OpmConfig::parse(content).unwrap();

        assert_eq!(config.interface.personality, "pacman");
        assert_eq!(config.interface.default_mode, "helper");
        assert_eq!(config.commands["install"], "-S");
        assert_eq!(config.shortcuts["s"], "sync");
        assert!(!config.ui.animation);
        assert!(config.ui.reduced_motion);
        assert_eq!(config.ui.theme, "minimal");
        assert_eq!(config.ui.progress_style, "blocks");
        assert_eq!(config.ui.unicode, "never");
        assert_eq!(
            config.install.default_root.as_deref(),
            Some("/tmp/opm-root")
        );
    }

    #[test]
    fn warns_and_falls_back_for_invalid_ui_options() {
        let content = r#"
[ui]
theme = "vaporwave"
progress_style = "spiral"
unicode = "maybe"
"#;
        let (config, warnings) = OpmConfig::parse_with_warnings(content).unwrap();
        assert_eq!(warnings.len(), 3);
        assert_eq!(config.ui.theme, "console");
        assert_eq!(config.ui.progress_style, "bar");
        assert_eq!(config.ui.unicode, "auto");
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

    #[test]
    fn rejects_excessive_audio_volume() {
        let content = r#"
[audio]
master_volume = 250
"#;
        assert!(OpmConfig::parse(content).is_err());
    }

    #[test]
    fn parses_valid_custom_sys_backend() {
        let content = r#"
[sys]
backend = "my-pm"
privilege_helper = "doas"

[sys.custom_backends.my-pm]
executable = "my-pm"
needs_privileges = true
search = ["search", "{package}"]
info = ["show", "{package}"]
install = ["add", "{package}"]
remove = ["del", "{package}"]
update = ["sync"]
upgrade = ["upgrade"]
list = ["list"]
clean = ["clean"]
"#;
        let config = OpmConfig::parse(content).unwrap();
        assert_eq!(config.sys.backend, "my-pm");
        assert_eq!(config.sys.privilege_helper, "doas");
        assert_eq!(config.sys.custom_backends["my-pm"].executable, "my-pm");
        assert!(config.sys.custom_backends["my-pm"].needs_privileges);
    }

    #[test]
    fn rejects_invalid_sys_backend_and_unsafe_custom_executable() {
        // Unknown backend
        assert!(OpmConfig::parse("[sys]\nbackend = \"ghost\"\n").is_err());
        // Invalid privilege helper
        assert!(OpmConfig::parse("[sys]\nprivilege_helper = \"magic\"\n").is_err());
        // Shadowing built-in backend name
        assert!(
            OpmConfig::parse(
                "[sys.custom_backends.apt]\nexecutable = \"my-apt\"\nlist = [\"list\"]\n"
            )
            .is_err()
        );
        // Shell metacharacter in executable
        assert!(
            OpmConfig::parse(
                "[sys.custom_backends.bad]\nexecutable = \"pm;rm\"\nlist = [\"list\"]\n"
            )
            .is_err()
        );
        // Empty executable
        assert!(
            OpmConfig::parse("[sys.custom_backends.empty]\nexecutable = \"\"\nlist = [\"list\"]\n")
                .is_err()
        );
        // No operations defined
        assert!(OpmConfig::parse("[sys.custom_backends.noop]\nexecutable = \"my-pm\"\n").is_err());
        // Package op missing {package} placeholder
        assert!(
            OpmConfig::parse(
                "[sys.custom_backends.noarg]\nexecutable = \"my-pm\"\ninstall = [\"install\"]\n"
            )
            .is_err()
        );
    }
}

fn validate_sys_config(sys: &SysConfig) -> Result<(), String> {
    const BUILTINS: &[&str] = &["pkg", "apt", "pacman", "dnf", "apk"];
    const HELPERS: &[&str] = &["auto", "sudo", "doas", "none"];

    if !HELPERS.contains(&sys.privilege_helper.as_str()) {
        return Err(format!(
            "Invalid sys.privilege_helper '{}'. Expected one of: auto, sudo, doas, none.",
            sys.privilege_helper
        ));
    }

    for (name, def) in &sys.custom_backends {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        {
            return Err(format!(
                "Invalid custom backend name '{name}': use lowercase letters, digits, '-' or '_'."
            ));
        }

        if name == "auto" || BUILTINS.contains(&name.as_str()) {
            return Err(format!(
                "Custom backend '{name}' cannot shadow a built-in backend name."
            ));
        }

        let exe = def.executable.trim();
        if exe.is_empty() {
            return Err(format!(
                "Custom backend '{name}' must specify a non-empty executable."
            ));
        }
        if exe.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    ';' | '|' | '&' | '`' | '$' | '(' | ')' | '<' | '>' | '\'' | '"'
                )
        }) {
            return Err(format!(
                "Custom backend '{name}' executable '{exe}' contains unsafe characters."
            ));
        }

        let ops: [(&str, &[String], bool); 8] = [
            ("search", &def.search, true),
            ("info", &def.info, true),
            ("install", &def.install, true),
            ("remove", &def.remove, true),
            ("update", &def.update, false),
            ("upgrade", &def.upgrade, false),
            ("list", &def.list, false),
            ("clean", &def.clean, false),
        ];

        let mut any_defined = false;
        for (op_name, args, needs_pkg) in ops {
            if args.is_empty() {
                continue;
            }
            any_defined = true;
            if args.iter().any(|a| a.chars().any(|c| c.is_control())) {
                return Err(format!(
                    "Custom backend '{name}' operation '{op_name}' contains control characters."
                ));
            }
            if needs_pkg && !args.iter().any(|a| a.contains("{package}")) {
                return Err(format!(
                    "Custom backend '{name}' operation '{op_name}' must include '{{package}}' placeholder."
                ));
            }
        }

        if !any_defined {
            return Err(format!(
                "Custom backend '{name}' must define at least one operation command."
            ));
        }
    }

    let backend = sys.backend.trim();
    if backend.is_empty() {
        return Err("sys.backend cannot be empty.".into());
    }
    if backend != "auto"
        && !BUILTINS.contains(&backend)
        && !sys.custom_backends.contains_key(backend)
    {
        return Err(format!(
            "Unknown sys.backend '{backend}'. Use 'auto', a built-in backend (pkg, apt, pacman, dnf, apk), or define it under [sys.custom_backends.{backend}]."
        ));
    }

    Ok(())
}
